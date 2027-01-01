import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { deflateSync } from 'node:zlib';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, type PDFRawStream } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import type { IBrowserLifecycleTestApi } from './documentLifecycleTestHelpers';
import {
    installPickerHandleFixture,
    lifecycle,
    expectTouchButtonRows,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    noteTexts,
    openPdfFromChooser,
    readDownloadBytes,
    setViewportSizeAndSettle,
    settleActiveOpen,
    waitForAnimationFrames,
} from './documentLifecycleTestHelpers';
import { readReadingView, openReadingBook } from './documentReadingTestHelpers';

describe('browser document lifecycle UI', () => {
    it('paints smooth small glyph edges on a high-DPI display', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 935, height: 1050 }, deviceScaleFactor: 2 });
        try {
            const pdf = await PDFDocument.create();
            const sheet = pdf.addPage([365, 610]);
            for (let line = 0; line < 12; line += 1) {
                sheet.drawText('A quick brown fox jumps over the lazy dog. 0123456789', { x: 25, y: 550 - line * 14, size: 10 });
            }
            await openPdfFromChooser(page, { name: 'small-type.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
            await settleActiveOpen(page);
            const canvas = page.locator(
                '.page_container--rendered[data-page="1"][data-page-raster="current"] .page_canvas__render-layer canvas',
            );
            const edges = await canvas.evaluate((node: HTMLCanvasElement) => {
                const { data } = node.getContext('2d')!.getImageData(0, 0, node.width, node.height);
                const shades = new Uint32Array(256);
                let count = 0;
                for (let i = 0; i < data.length; i += 4) {
                    const value = data[i]!;
                    if (value > 0 && value < 255) {
                        shades[value]! += 1;
                        count += 1;
                    }
                }
                const topThree = shades
                    .sort()
                    .slice(-3)
                    .reduce((sum, n) => sum + n, 0);
                return { count, concentration: topThree / count };
            });
            // Four-sample path antialiasing reduces almost every curved edge to three intermediate grays.
            expect(edges.count).toBeGreaterThan(1000);
            expect(edges.concentration).toBeLessThan(0.5);
        } finally {
            await page.context().close();
        }
    });

    it('opens a tall sheet at reading density across the visible area with no placeholder animation', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1320, height: 900 }, deviceScaleFactor: 2 });
        try {
            const pdf = await PDFDocument.create();
            const sheet = pdf.addPage([420, 7000]);
            sheet.drawRectangle({ x: 0, y: 0, width: 420, height: 7000 });
            await page.addInitScript(() => {
                function sample() {
                    const viewer = document.querySelector<HTMLElement>('#pdf-viewer');
                    const first = viewer?.querySelector<HTMLElement>('.page_container[data-page="1"]');
                    const paper = first?.getBoundingClientRect();
                    const root = document.documentElement;
                    if (document.querySelector('.document-page-skeleton')?.getAnimations({ subtree: true }).length) {
                        root.dataset.animatedPaper = 'true';
                    }
                    if (viewer && first && paper && !document.querySelector('.document-viewer-chassis__opening-page')) {
                        const view = viewer.getBoundingClientRect();
                        const left = Math.max(view.left + viewer.clientLeft, paper.left);
                        const right = Math.min(view.left + viewer.clientLeft + viewer.clientWidth, paper.right);
                        const top = Math.max(view.top + viewer.clientTop, paper.top);
                        const bottom = Math.min(view.top + viewer.clientTop + viewer.clientHeight, paper.bottom);
                        const canvases = Array.from(first.querySelectorAll<HTMLCanvasElement>('.page_canvas canvas')).filter((canvas) =>
                            canvas.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }),
                        );
                        if (canvases.length && right > left && bottom > top) {
                            const density = [];
                            for (const y of [top + 2, bottom - 2]) {
                                for (const x of [left + 2, right - 2]) {
                                    let sharpness = 0;
                                    for (const canvas of canvases) {
                                        const rect = canvas.getBoundingClientRect();
                                        if (x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom) {
                                            const scale = canvas.width / rect.width;
                                            const pixel = canvas
                                                .getContext('2d')!
                                                .getImageData(
                                                    (x - rect.left) * scale,
                                                    ((y - rect.top) * canvas.height) / rect.height,
                                                    1,
                                                    1,
                                                );
                                            if (pixel.data[0] === 0 && pixel.data[3] === 255) {
                                                sharpness = scale;
                                            }
                                        }
                                    }
                                    density.push(sharpness);
                                }
                            }
                            root.dataset.firstDensity = String(Math.min(...density));
                            return;
                        }
                    }
                    requestAnimationFrame(sample);
                }
                requestAnimationFrame(sample);
            });
            await openPdfFromChooser(page, { name: 'tall-sheet.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
            await settleActiveOpen(page);
            await page.locator('html[data-first-density]').waitFor({ state: 'attached' });
            expect(await page.locator('html').getAttribute('data-animated-paper')).toBeNull();
            expect(Number(await page.locator('html').getAttribute('data-first-density'))).toBeCloseTo(2, 2);
            // Both endpoints must be included when a page edge reaches the
            // scroll limit, even if the other axis has no scroll range.
            const viewer = page.locator('#pdf-viewer');
            for (const end of [true, false]) {
                await viewer.evaluate((element, last) => {
                    element.scrollTop = last ? element.scrollHeight : 0;
                }, end);
                await expect
                    .poll(() =>
                        viewer.evaluate((element, last) => {
                            const paper = element.querySelector('.page_container[data-page="1"]')!.getBoundingClientRect();
                            const y = last ? paper.bottom - 2 : paper.top + 2;
                            return [...element.querySelectorAll<HTMLCanvasElement>('.page_canvas canvas')].some((canvas) => {
                                const rect = canvas.getBoundingClientRect();
                                return (
                                    rect.top <= y &&
                                    y < rect.bottom &&
                                    canvas.width >= rect.width * devicePixelRatio &&
                                    canvas.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })
                                );
                            });
                        }, end),
                    )
                    .toBe(true);
            }
        } finally {
            await page.context().close();
        }
    });

    it('returns from Fit Height to Fit Width without showing a magnified low-resolution frame', async () => {
        // The entire Fit Width page fits the retained surface budget even on the lowest tier.
        const page = await lifecycle.browser.newPage({ viewport: { width: 860, height: 620 }, deviceScaleFactor: 2 });
        try {
            const pdf = await PDFDocument.create();
            const sheet = pdf.addPage([640, 904]);
            for (let y = 860; y > 20; y -= 15) {
                sheet.drawText('Small type stays sharp when changing reading size.', { x: 35, y, size: 10 });
            }
            await openPdfFromChooser(page, {
                name: 'reading-size.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await settleActiveOpen(page);
            const current = page.locator('.page_container[data-page="1"][data-page-raster="current"] .page_canvas__render-layer canvas');
            const width = (await current.boundingBox())!.width;
            await page.keyboard.press('ControlOrMeta+2');
            await expect.poll(async () => (await current.boundingBox())!.width).toBeLessThan(width / 2);
            await page.evaluate((wide) => {
                function sample() {
                    const canvas = document.querySelector<HTMLCanvasElement>(
                        '.page_container[data-page="1"] .page_canvas__render-layer canvas',
                    );
                    if (canvas && canvas.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) {
                        const rect = canvas.getBoundingClientRect();
                        if (rect.width >= wide - 1) {
                            document.documentElement.dataset.firstWideDensity = String(canvas.width / rect.width);
                            return;
                        }
                    }
                    requestAnimationFrame(sample);
                }
                requestAnimationFrame(sample);
            }, width);
            await page.keyboard.press('ControlOrMeta+1');
            await page.locator('html[data-first-wide-density]').waitFor({ state: 'attached' });
            expect(Number(await page.locator('html').getAttribute('data-first-wide-density'))).toBeCloseTo(2, 2);
            await expect.poll(async () => (await current.boundingBox())!.width).toBeCloseTo(width, 1);
        } finally {
            await page.context().close();
        }
    });

    it('shows a prefetched scan at reading resolution on the first frame that scrolls it into view', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1900, height: 900 }, deviceScaleFactor: 2 });
        try {
            const pdf = await PDFDocument.create();
            const scan = pdf.context.register(
                pdf.context.flateStream(new Uint8Array(800 * 600).fill(80), {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 800,
                    Height: 600,
                    ColorSpace: 'DeviceGray',
                    BitsPerComponent: 8,
                }),
            );
            for (let i = 0; i < 4; i += 1) {
                const sheet = pdf.addPage([800, 600]);
                sheet.node.set(PDFName.of('Resources'), pdf.context.obj({ XObject: { Scan: scan } }));
                sheet.node.set(PDFName.of('Contents'), pdf.context.register(pdf.context.stream('q 800 0 0 600 0 0 cm /Scan Do Q')));
            }
            await openPdfFromChooser(page, {
                name: 'scanned-spreads.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await settleActiveOpen(page);
            const canvas = (n: number) => page.locator(`.page_container--rendered[data-page="${n}"] .page_canvas__render-layer canvas`);
            const readingSize = await canvas(1).evaluate((node: HTMLCanvasElement) => [node.width, node.height]);
            const next = await canvas(2).elementHandle();
            expect(
                await next.evaluate((node: HTMLCanvasElement) => {
                    const ink = node.getContext('2d')!.getImageData(node.width / 2, node.height / 2, 1, 1);
                    return { size: [node.width, node.height], gray: ink.data[0] };
                }),
            ).toEqual({ size: readingSize, gray: 80 });
            await page.mouse.move(900, 600);
            await page.mouse.wheel(0, 1000);
            await page.locator('.page_container[data-page="2"][data-page-layer-readiness="ready"]').waitFor();
            expect(await next.evaluate((node) => node.isConnected && node.getBoundingClientRect().top < window.innerHeight)).toBe(true);
        } finally {
            await page.context().close();
        }
    });

    it('fits a high-DPI page without overlapping loading bars after a viewer stylesheet fails to load', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1150, height: 1002 }, deviceScaleFactor: 2 });
        try {
            const pdf = await PDFDocument.create();
            for (let i = 0; i < 12; i += 1) {
                pdf.addPage([793, 566]).drawText(`Spread ${i + 1}`, { x: 50, y: 450 });
            }
            await openPdfFromChooser(page, { name: 'spreads.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
            const first = page.locator('.page_container--rendered[data-page="1"]').first();
            await first.waitFor();
            await settleActiveOpen(page);
            await page.getByRole('button', { name: 'Close Tab' }).click();
            const recent = page.locator('[data-recent-open-actionable="true"] .recent-open').filter({ hasText: 'spreads.pdf' });
            await recent.waitFor();

            // Production splits the viewer's styles into a lazy asset. Nuxt can mount
            // its JS after this request fails, so a rendered canvas alone proves too little.
            let interrupted = false;
            await page.route(
                '**/pdfViewer.*.css',
                async (route) => {
                    interrupted = true;
                    await route.abort('aborted');
                },
                { times: 1 },
            );
            await page.reload({ waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await recent.click();
            await first.waitFor();
            await settleActiveOpen(page);
            if (process.env.EVB_BROWSER_INTEGRATION_USE_PREBUILT === '1') {
                expect(interrupted).toBe(true);
            }
            const layout = await first.evaluate((sheet) => {
                const paper = sheet.getBoundingClientRect();
                const canvas = sheet.querySelector('.page_canvas__render-layer canvas')!.getBoundingClientRect();
                const placeholders = sheet.closest('[data-pdf-page-track]')!.querySelectorAll('.document-page-skeleton');
                return {
                    width: canvas.width / paper.width,
                    height: canvas.height / paper.height,
                    covered: Array.from(placeholders).some((placeholder) => {
                        const rect = placeholder.getBoundingClientRect();
                        return rect.top < paper.bottom && rect.bottom > paper.top && rect.left < paper.right && rect.right > paper.left;
                    }),
                };
            });
            expect(layout).toEqual({ width: 1, height: 1, covered: false });
        } finally {
            await page.context().close();
        }
    });

    it('paints only the scan used by each page of a book with shared image resources', async () => {
        const pdf = await PDFDocument.create();
        const images = pdf.context.obj({});
        const colors: number[][] = [];
        pdf.catalog.Pages().set(PDFName.of('Resources'), pdf.context.obj({ XObject: images }));
        function addScan(scan: PDFRawStream, color: number[]) {
            const name = PDFName.of('Scan' + colors.length);
            colors.push(color);
            images.set(name, pdf.context.register(scan));
            const sheet = pdf.addPage([500, 300]);
            sheet.node.delete(PDFName.of('Resources'));
            sheet.node.set(
                PDFName.of('Contents'),
                pdf.context.register(pdf.context.stream('q 500 0 0 300 0 0 cm ' + name.toString() + ' Do Q')),
            );
        }
        // The first three scans together exceed the per-page budget. The last
        // RGB scan also exceeds the ordinary 64 MiB per-stream limit on its own.
        for (const { height, color } of [
            { height: 3000, color: [180, 90, 60] },
            { height: 3000, color: [60, 140, 200] },
            { height: 3000, color: [80, 170, 90] },
            { height: 5000, color: [130, 70, 190] },
        ]) {
            const samples = Buffer.alloc(5000 * height * 3, Buffer.from(color));
            addScan(
                pdf.context.stream(deflateSync(samples, { level: 1 }), {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 5000,
                    Height: height,
                    ColorSpace: 'DeviceRGB',
                    BitsPerComponent: 8,
                    Filter: 'FlateDecode',
                }),
                color,
            );
        }
        // One white Group 4 row per bit. At 120 MP this requires a tiled scan.
        // BlackIs1 makes white samples zero in DeviceGray.
        addScan(
            pdf.context.stream(new Uint8Array(1500).fill(255), {
                Type: 'XObject',
                Subtype: 'Image',
                Width: 10000,
                Height: 12000,
                ColorSpace: 'DeviceGray',
                BitsPerComponent: 1,
                Filter: 'CCITTFaxDecode',
                DecodeParms: { K: -1, Columns: 10000, BlackIs1: true, EndOfBlock: false },
            }),
            [0, 0, 0],
        );
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 900 } });
        const problems = collectConsoleProblems(page);
        try {
            await openPdfFromChooser(page, {
                name: 'shared-scans.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            for (const [index, color] of colors.entries()) {
                const sheet = '.page_container[data-page="' + (index + 1) + '"]';
                await page.locator(sheet).first().scrollIntoViewIfNeeded();
                const canvas = page.locator(sheet + '.page_container--rendered .page_canvas__render-layer canvas').first();
                const pixel = await canvas.evaluate((node: HTMLCanvasElement) =>
                    Array.from(node.getContext('2d')!.getImageData(node.width / 2, node.height / 2, 1, 1).data),
                );
                expect(pixel).toEqual([...color, 255]);
            }
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });

    it('keeps the rendered document and tab identity after a corrupt replacement is rejected', async () => {
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            await page.addInitScript(() => {
                // Sandboxed dev-tool frames have no sessionStorage; only the viewer needs the picker fixture.
                if (window !== window.top) {
                    return;
                }
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);

            const validChooserPromise = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            const validChooser = await validChooserPromise;
            await validChooser.setFiles(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'));

            const renderedCanvas = page.locator('.page_container--rendered canvas').first();
            await renderedCanvas.waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            await page.evaluate(async () => {
                const testApi = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                if (!(await testApi?.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('Active browser document did not settle');
                }
            });
            const activeTab = page.locator('[data-tab-list] [role="tab"][aria-selected="true"]');
            await expect.poll(() => activeTab.textContent()).toContain('generated-text.pdf');
            const canvasCountBefore = await page.locator('.page_container--rendered canvas').count();

            const corruptChooserPromise = page.waitForEvent('filechooser');
            await page.keyboard.press('Control+O');
            const corruptChooser = await corruptChooserPromise;
            await corruptChooser.setFiles({
                name: 'corrupt-replacement.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from('%PDF-1.7\ncorrupt and truncated'),
            });

            await page.locator('.app-toast-failure').filter({ hasText: 'Could not open the file' }).waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            await expect.poll(() => activeTab.textContent()).toContain('generated-text.pdf');
            await expect.poll(() => renderedCanvas.isVisible()).toBe(true);
            expect(await page.locator('.page_container--rendered canvas').count()).toBe(canvasCountBefore);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });

    // R4: with "Reopen documents where I left off" off, a document opened in
    // the tab that closing the last tab leaves starts at page 1 with the
    // default zoom and no view rotation, whatever the closed document showed.
    // R4: with "Reopen documents where I left off" on, a Recent PDF reopens at
    // the page, zoom and view rotation it was closed at, also after a Save; a
    // file of the same name and page count with other bytes opens at its start.
    it.each(['download', 'file-handle'] as const)(
        'reopens a Recent PDF where the reader left it, and other bytes of that name at their start (%s)',
        async (saveMode) => {
            const context = await lifecycle.browser.newContext({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            const readView = () => readReadingView(page);
            const settle = () => settleActiveOpen(page);
            const openFile = (label: string) => openReadingBook(page, label, 'reading-view.pdf');
            try {
                if (saveMode !== 'download') {
                    await page.addInitScript(installPickerHandleFixture);
                }
                await page.addInitScript((mode) => {
                    Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                    window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                    if (mode === 'download') {
                        Reflect.set(window, 'showSaveFilePicker', undefined);
                        return;
                    }
                    // A File is a structured-cloneable picker-handle fixture. Its
                    // prototype methods survive an IndexedDB round trip and reload,
                    // and the actual bytes and writes live in a real OPFS file.
                    // Chromium 153 traps when deserializing native OPFS handles.
                    Reflect.set(window, 'showSaveFilePicker', async () => new File([], 'reading-view.pdf'));
                }, saveMode);
                await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
                await waitForOpenFileReady(page);
                keepFileChooserInterceptionEnabled(page);
                await page.locator('.rail-item', { hasText: 'Settings' }).click();
                await page.getByRole('switch', { name: 'Reopen documents where I left off' }).click();
                await expect
                    .poll(() => page.getByRole('switch', { name: 'Reopen documents where I left off' }).getAttribute('aria-checked'))
                    .toBe('true');
                await page.locator('.rail-item', { hasText: 'Recent Files' }).click();
                await openFile('Reading');
                const opened = await readView();

                await page.locator('.page-controls-display').click();
                await page.locator('.page-controls-inline-input').fill('4');
                await page.keyboard.press('Enter');
                await page.locator('#editor-global-toolbar-host button[aria-label^="Zoom In"]:not([disabled])').first().click();
                await expect.poll(async () => (await readView()).zoom, { timeout: 15_000 }).not.toBe(opened.zoom);
                await page.getByRole('button', { name: 'View', exact: true }).click();
                await page
                    .getByRole('menuitem', {
                        name: 'Rotate View Clockwise',
                        exact: true,
                    })
                    .click();
                await expect.poll(readView, { timeout: 15_000 }).toMatchObject({
                    indicator: '4',
                    landscape: true,
                });
                // An ordinary Save of a note writes the reader's own bytes; the view stays theirs.
                await page
                    .getByRole('button', {
                        name: 'Place a note on the page.',
                        exact: true,
                    })
                    .click();
                await page
                    .locator(
                        '.workspace-host[data-workspace-active="true"] .page_container--rendered[data-page="4"]:not([aria-busy="true"])',
                    )
                    .first()
                    .click({
                        position: {
                            x: 80,
                            y: 80,
                        },
                    });
                await page
                    .getByRole('textbox', {
                        name: 'Write annotation note',
                        exact: true,
                    })
                    .fill('Saved where I left off');
                await page
                    .getByRole('button', {
                        name: 'Minimize note',
                        exact: true,
                    })
                    .click();
                // The button's name is its tooltip, which changes once nothing is left to save.
                const save = page.locator('.save-split-primary').first();
                const download = saveMode === 'download' ? page.waitForEvent('download') : null;
                await save.click();
                if (download) {
                    expect(noteTexts(await PDFDocument.load(await readDownloadBytes(await download)))).toEqual(
                        new Set(['Saved where I left off']),
                    );
                }
                await expect
                    .poll(async () => [await save.getAttribute('aria-busy'), await save.isDisabled()], { timeout: 15_000 })
                    .toEqual(['false', true]);
                if (saveMode === 'file-handle') {
                    const bytes = await page.evaluate(async () => {
                        const root = await navigator.storage.getDirectory();
                        const handle = await root.getFileHandle('reading-view.pdf');
                        return Array.from(new Uint8Array(await (await handle.getFile()).arrayBuffer()));
                    });
                    expect(noteTexts(await PDFDocument.load(Uint8Array.from(bytes)))).toEqual(new Set(['Saved where I left off']));
                }
                await expect.poll(readView, { timeout: 15_000 }).toMatchObject({
                    indicator: '4',
                    visibleText: 'Reading page 4',
                    landscape: true,
                });
                const left = await readView();
                await page.screenshot({ path: resolve(process.cwd(), `.devkit/browser-recent-reading-view-${saveMode}-left.png`) });
                // A reload leaves nothing of the closed view but what Recent stored.
                // Close remembers the view before its tab goes, so the reload waits for that.
                const closeAndReload = async () => {
                    await page.getByRole('button', { name: 'Close Tab' }).click();
                    await expect
                        .poll(() => page.locator('[data-tab-list] [role="tab"]').filter({ hasText: '.pdf' }).count(), { timeout: 15_000 })
                        .toBe(0);
                    await page.locator('.workspace-host[data-workspace-active="true"] .workspace-host__start').waitFor();
                    await page.reload({ waitUntil: 'domcontentloaded' });
                    await waitForOpenFileReady(page);
                };
                const reopenFromRecent = async (name: string) => {
                    await page.locator('[data-recent-open-actionable="true"] .recent-open').filter({ hasText: name }).click();
                    await page
                        .locator('.workspace-host[data-workspace-active="true"] .page_container--rendered')
                        .first()
                        .waitFor({ timeout: 30_000 });
                    await settle();
                };
                await closeAndReload();

                await reopenFromRecent('reading-view.pdf');
                await expect.poll(readView, { timeout: 15_000 }).toEqual(left);
                await page.screenshot({ path: resolve(process.cwd(), `.devkit/browser-recent-reading-view-${saveMode}-restored.png`) });
                await closeAndReload();

                await openFile('Changed');
                await expect.poll(readView, { timeout: 15_000 }).toEqual({
                    ...opened,
                    visibleText: 'Changed page 1',
                });
                await page.screenshot({
                    path: resolve(process.cwd(), `.devkit/browser-recent-reading-view-${saveMode}-changed-bytes.png`),
                });
                expect(problems).toEqual([]);
            } finally {
                await context.close();
            }
        },
    );
});

// L2: returning to a tab whose 2D canvas backing store was lost or evicted
// while hidden or frozen must repaint the affected pages instead of leaving
// blank white surfaces until a full page reload.
it.each(['context-lost-while-hidden', 'silent-eviction-on-resume'] as const)(
    'repaints PDF pages whose canvas backing store was lost while the tab was inactive (%s)',
    async (mode) => {
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 412,
                height: 915,
            },
        });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        const countCanvasInkPixels = (pageNumber: number) =>
            page.evaluate((targetPage: number) => {
                const canvas = document.querySelector<HTMLCanvasElement>(
                    `.workspace-host[data-workspace-active="true"] .page_container[data-page="${targetPage}"] .page_canvas__render-layer canvas`,
                );
                if (!canvas || canvas.width <= 0 || canvas.height <= 0) {
                    return null;
                }
                const sample = document.createElement('canvas');
                sample.width = 64;
                sample.height = 64;
                const ctx = sample.getContext('2d', { willReadFrequently: true });
                if (!ctx) {
                    return null;
                }
                ctx.drawImage(canvas, 0, 0, sample.width, sample.height);
                const { data } = ctx.getImageData(0, 0, sample.width, sample.height);
                let ink = 0;
                for (let index = 0; index < data.length; index += 4) {
                    if (data[index + 3]! > 0 && Math.min(data[index]!, data[index + 1]!, data[index + 2]!) < 240) {
                        ink += 1;
                    }
                }
                return ink;
            }, pageNumber);
        try {
            await page.addInitScript(() => {
                // Sandboxed dev-tool frames have no sessionStorage; only the viewer needs the picker fixture.
                if (window !== window.top) {
                    return;
                }
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            await openReadingBook(page, 'InactiveTab', 'inactive-tab-blank.pdf');

            // Wait for page 1 (visible) and pre-rendered nearby page 3 to paint.
            await expect.poll(() => countCanvasInkPixels(1), { timeout: 15_000 }).toBeGreaterThan(0);
            await expect.poll(() => countCanvasInkPixels(3), { timeout: 15_000 }).toBeGreaterThan(0);

            // Simulate the browser tab going to the background and purging the
            // 2D canvas backing store of page 3 (with or without contextlost).
            await page.evaluate((scenario) => {
                Object.defineProperty(document, 'visibilityState', {
                    configurable: true,
                    get: () => 'hidden',
                });
                Object.defineProperty(document, 'hidden', {
                    configurable: true,
                    get: () => true,
                });
                document.dispatchEvent(new Event('visibilitychange'));
                if (scenario === 'silent-eviction-on-resume') {
                    document.dispatchEvent(new Event('freeze'));
                }
                const canvas = document.querySelector<HTMLCanvasElement>(
                    '.workspace-host[data-workspace-active="true"] .page_container[data-page="3"] .page_canvas__render-layer canvas',
                );
                if (!canvas) {
                    throw new Error('Expected pre-rendered page 3 canvas');
                }
                const ctx = canvas.getContext('2d');
                ctx?.clearRect(0, 0, canvas.width, canvas.height);
                if (scenario === 'context-lost-while-hidden') {
                    canvas.dispatchEvent(new Event('contextlost', { cancelable: true }));
                    canvas.dispatchEvent(new Event('contextrestored'));
                }
            }, mode);

            // Return to the tab.
            await page.evaluate((scenario) => {
                Reflect.deleteProperty(document, 'visibilityState');
                Reflect.deleteProperty(document, 'hidden');
                if (scenario === 'silent-eviction-on-resume') {
                    document.dispatchEvent(new Event('resume'));
                }
                document.dispatchEvent(new Event('visibilitychange'));
            }, mode);

            // Scroll to page 3 using trusted wheel input, matching the video.
            const viewportBox = await page
                .locator('.workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]')
                .first()
                .boundingBox();
            expect(viewportBox).not.toBeNull();
            await page.mouse.move(viewportBox!.x + viewportBox!.width / 2, viewportBox!.y + viewportBox!.height / 2);
            for (let step = 0; step < 12; step += 1) {
                const indicator = (await readReadingView(page)).indicator;
                if (indicator === '3') {
                    break;
                }
                await page.mouse.wheel(0, 220);
                await waitForAnimationFrames(page, 2);
            }
            await expect.poll(async () => (await readReadingView(page)).indicator, { timeout: 10_000 }).toBe('3');
            // L2: page 3 must have painted ink pixels, not a blank white surface.
            await expect.poll(() => countCanvasInkPixels(3), { timeout: 10_000 }).toBeGreaterThan(0);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    },
);

it('keeps the PDF point between moving fingers through successive mobile pinches', async () => {
    const page = await lifecycle.browser.newPage({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 830 } });
    try {
        const pdf = await PDFDocument.create();
        for (let index = 0; index < 60; index += 1) {
            pdf.addPage([612, 792]).drawText(String(index + 1), { x: 60, y: 400 });
        }
        await openPdfFromChooser(page, { name: 'pinch.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const viewport = page.locator('[data-document-viewer-chassis-viewport]');
        await viewport.evaluate((element) => {
            element.scrollTop = Math.floor(element.scrollHeight * 0.4);
        });
        const sheet = viewport.locator('.page_container--rendered[data-page="25"]');
        await sheet.waitFor();
        const start = (await sheet.boundingBox())!;
        const x = 195;
        const y = Math.round(start.y + start.height / 2);
        const cdp = await page.context().newCDPSession(page);
        // A stationary midpoint masks drift: the viewer can reuse the last
        // placement. Pan between packets while keeping the same PDF point.
        let centerY = y;
        let width = start.width;
        for (const direction of [1, 1, -1]) {
            for (let step = 0; step <= 24; step += 1) {
                const radius = direction > 0 ? 50 + step * 2 : 98 - step * 2;
                if (step > 0) {
                    centerY += direction * 2;
                }
                await cdp.send('Input.dispatchTouchEvent', {
                    type: step === 0 ? 'touchStart' : 'touchMove',
                    touchPoints: [
                        { x: x - radius, y: centerY, id: 1 },
                        { x: x + radius, y: centerY, id: 2 },
                    ],
                });
            }
            await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
            const rect = (await sheet.boundingBox())!;
            expect(direction > 0 ? rect.width / width : width / rect.width).toBeGreaterThan(1.8);
            expect(Math.abs(rect.y + rect.height * ((y - start.y) / start.height) - centerY)).toBeLessThan(2);
            expect(Math.abs(rect.x + rect.width * ((x - start.x) / start.width) - x)).toBeLessThan(2);
            expect(await page.evaluate(() => window.visualViewport?.scale)).toBe(1);
            width = rect.width;
        }
    } finally {
        await page.close();
    }
});

it('keeps a different-height Fit Height neighbor aligned through pinch release', async () => {
    const page = await lifecycle.browser.newPage({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 668 } });
    try {
        const pdf = await PDFDocument.create();
        const tall = pdf.addPage([280, 800]);
        tall.drawText('Anchor', { x: 20, y: 400 });
        const short = pdf.addPage([280, 400]);
        short.drawText('Back', { x: 20, y: 320 });
        short.node.addAnnot(
            pdf.context.register(
                pdf.context.obj({
                    Type: 'Annot',
                    Subtype: 'Link',
                    Rect: [20, 315, 100, 345],
                    Dest: [tall.ref, PDFName.of('Fit')],
                }),
            ),
        );
        await openPdfFromChooser(page, { name: 'row-scales.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        await page.keyboard.press('ControlOrMeta+2');
        const viewport = page.locator('[data-document-viewer-chassis-viewport]');
        const first = viewport.locator('.page_container[data-page="1"]');
        const second = viewport.locator('.page_container[data-page="2"]');
        await expect.poll(async () => (await second.boundingBox())!.height / (await first.boundingBox())!.height).toBeCloseTo(1, 2);
        const initial = (await first.boundingBox())!;
        const { x, y } = await viewport.evaluate((element) => {
            element.scrollTop = element.clientHeight * 0.4;
            const box = element.getBoundingClientRect();
            return { x: box.x + box.width / 2, y: box.y + box.height / 3 };
        });
        const text = second.locator('.text-layer span').first();
        const link = second.locator('.linkAnnotation').first();
        await Promise.all([text.waitFor(), link.waitFor()]);
        const measure = () => Promise.all([first, second, text, link].map(async (node) => (await node.boundingBox())!));
        const cdp = await page.context().newCDPSession(page);
        for (const radius of [50, 45, 40]) {
            await cdp.send('Input.dispatchTouchEvent', {
                type: radius === 50 ? 'touchStart' : 'touchMove',
                touchPoints: [
                    { x: x - radius, y, id: 1 },
                    { x: x + radius, y, id: 2 },
                ],
            });
        }
        await waitForAnimationFrames(page, 2);
        const held = await measure();
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await waitForAnimationFrames(page, 3);
        const final = await measure();
        expect(held[0]!.height / initial.height).toBeCloseTo(0.8, 2);
        expect(held[1]!.y).toBeLessThan(600);
        expect(final[1]!.height / final[0]!.height).toBeCloseTo(0.5, 2);
        for (const [index, box] of final.entries()) {
            for (const axis of ['width', 'height', 'x', 'y'] as const) {
                expect(Math.abs(held[index]![axis] - box[axis])).toBeLessThan(2);
            }
        }
    } finally {
        await page.context().close();
    }
});

it('scales the gap and page shadow around the pinch point through zoom and release', async () => {
    const page = await lifecycle.browser.newPage({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 668 } });
    try {
        const pdf = await PDFDocument.create();
        // A fractional page height rounds down in the layout, never in the preview.
        for (let index = 0; index < 6; index += 1) {
            pdf.addPage([280, 400.6]).drawText(`Page ${index + 1}`, { x: 20, y: 200 });
        }
        await openPdfFromChooser(page, { name: 'equal-pages.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const viewport = page.locator('[data-document-viewer-chassis-viewport]');
        const sheets = [2, 3].map((number) => viewport.locator(`.page_container--rendered[data-page="${number}"]`));
        // The gap's middle at the viewport centre, which later zoom writes keep.
        await viewport.evaluate((element) => {
            const [upper, lower] = [2, 3].map((number) =>
                element.querySelector(`.page_container[data-page="${number}"]`)!.getBoundingClientRect(),
            );
            const box = element.getBoundingClientRect();
            element.scrollTop += (upper!.bottom + lower!.top) / 2 - (box.top + box.height / 2);
        });
        await Promise.all(sheets.map((sheet) => sheet.waitFor()));
        const measure = async () => {
            const [upper, lower] = await Promise.all(sheets.map(async (sheet) => (await sheet.boundingBox())!));
            return { boxes: [upper!, lower!], edge: upper!.y + upper!.height, gap: lower!.y - upper!.y - upper!.height };
        };
        const readShadow = () =>
            sheets[0]!.locator('.page_canvas').evaluate((canvas) => {
                const lengths = getComputedStyle(canvas).boxShadow.match(/-?[\d.]+px/g) ?? [];
                return { offset: Number.parseFloat(lengths[1]!), blur: Number.parseFloat(lengths[2]!) };
            });
        const initialShadow = await readShadow();
        expect(initialShadow.offset).toBeGreaterThan(0);
        expect(initialShadow.blur).toBeGreaterThan(0);
        const initial = await measure();
        expect(initial.gap).toBeGreaterThan(4);
        const cdp = await page.context().newCDPSession(page);
        // Pinching back to the start scale ends in Fit Width once the gesture
        // settles; that zoom write keeps the gap's point too.
        const fitWidth = page.locator('#compact-bottom-chips-host').getByRole('button', { name: 'Fit Width' });
        let before = initial;
        for (const [radii, settled] of [
            [[50, 65, 80], 'visible'],
            [[80, 65, 50], 'hidden'],
        ] as const) {
            const y = before.edge + before.gap / 2;
            for (const [step, radius] of radii.entries()) {
                await cdp.send('Input.dispatchTouchEvent', {
                    type: step === 0 ? 'touchStart' : 'touchMove',
                    touchPoints: [
                        { x: 195 - radius, y, id: 1 },
                        { x: 195 + radius, y, id: 2 },
                    ],
                });
            }
            await waitForAnimationFrames(page, 2);
            const held = await measure();
            const zoomingIn = before === initial;
            if (zoomingIn) {
                // Keep the wheel idle timeout in the future while rendering can run.
                const now = Date.now();
                await page.clock.install({ time: now });
                await page.clock.pauseAt(now + 1000);
            }
            await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
            if (zoomingIn) {
                await page.clock.runFor(48);
                const sharpWidth = () =>
                    sheets[1]!.evaluate((sheet) => {
                        const canvas = sheet.querySelector<HTMLCanvasElement>('.page_canvas__render-layer canvas');
                        return sheet.getAttribute('data-page-raster') === 'current' && canvas?.width === sheet.clientWidth
                            ? canvas.width
                            : 0;
                    });
                await expect.poll(sharpWidth, { timeout: 15_000 }).toBeGreaterThan(initial.boxes[1]!.width);
                await page.clock.resume();
            }
            await fitWidth.waitFor({ state: settled });
            await waitForAnimationFrames(page, 3);
            const final = await measure();
            expect(held.boxes[0]!.height / before.boxes[0]!.height).toBeCloseTo(radii.at(-1)! / radii[0]!, 1);
            // After the compositor transform is removed, the new paper must
            // keep the same shadow proportions it had under the fingers.
            const shadow = await readShadow();
            const ratio = final.boxes[0]!.width / initial.boxes[0]!.width;
            expect(shadow.offset / initialShadow.offset).toBeCloseTo(ratio, 2);
            expect(shadow.blur / initialShadow.blur).toBeCloseTo(ratio, 2);
            const expectedGap = before.gap * (radii.at(-1)! / radii[0]!);
            for (const frame of [held, final]) {
                expect(Math.abs(frame.gap - expectedGap)).toBeLessThan(0.1);
                expect(Math.abs(frame.edge + frame.gap / 2 - y)).toBeLessThan(1);
            }
            for (const [index, box] of final.boxes.entries()) {
                for (const axis of ['width', 'height', 'x', 'y'] as const) {
                    expect(Math.abs(held.boxes[index]![axis] - box[axis])).toBeLessThan(2);
                }
            }
            before = final;
        }
    } finally {
        await page.context().close();
    }
});

it('keeps facing pages in place when a pinch settles on a fractional display scale', async () => {
    const page = await lifecycle.browser.newPage({
        hasTouch: true,
        isMobile: true,
        viewport: { width: 390, height: 844 },
        deviceScaleFactor: 2.625,
    });
    try {
        const pdf = await PDFDocument.create();
        for (let index = 0; index < 4; index += 1) {
            pdf.addPage([595.28, 841.89]).drawText(`Page ${index + 1}`, { x: 180, y: 460, size: 22 });
        }
        await openPdfFromChooser(page, { name: 'facing.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        await page.getByRole('button', { name: 'More tools' }).click();
        await page.getByRole('menuitem', { name: 'View' }).click();
        await page.getByRole('menuitemradio', { name: 'Facing Pages' }).click();
        const viewport = page.locator('[data-document-viewer-chassis-viewport]');
        const sheets = [1, 2].map((number) => viewport.locator(`.page_container--rendered[data-page="${number}"]`));
        await Promise.all(sheets.map((sheet) => sheet.waitFor()));
        await waitForAnimationFrames(page, 3);
        const measure = async () => {
            const [left, right] = await Promise.all(sheets.map(async (sheet) => (await sheet.boundingBox())!));
            return [left!, right!].flatMap((box) => [box.x, box.y, box.x + box.width, box.y + box.height]);
        };
        const expectWithin = (from: number[], to: number[], limit: number) => {
            for (const [index, edge] of to.entries()) {
                expect(Math.abs(edge - from[index]!)).toBeLessThan(limit);
            }
        };
        const initial = await measure();
        const x = (initial[0]! + initial[2]!) / 2;
        const y = (initial[1]! + initial[3]!) / 2;
        const cdp = await page.context().newCDPSession(page);
        const touch = (type: 'touchStart' | 'touchMove', radius: number) =>
            cdp.send('Input.dispatchTouchEvent', {
                type,
                touchPoints: [
                    { x: x - radius, y, id: 1 },
                    { x: x + radius, y, id: 2 },
                ],
            });
        await touch('touchStart', 48);
        await touch('touchMove', 48.05);
        await waitForAnimationFrames(page, 2);
        // The pages are painted at their committed size when the fingers start to move.
        expectWithin(initial, await measure(), 1);
        // Hold each page 0.03px under 384px, the case an 8px grid for a 21/8 scale rounds furthest.
        for (let step = 1; step <= 12; step += 1) {
            await touch('touchMove', 48.05 + (111.7 - 48.05) * (step / 12));
        }
        await waitForAnimationFrames(page, 2);
        const held = await measure();
        expect(held[2]! - held[0]!).toBeGreaterThan(383);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await page.locator('#compact-bottom-chips-host').getByRole('button', { name: 'Fit Width' }).waitFor();
        await waitForAnimationFrames(page, 3);
        // Each edge moves less than two device pixels plus the whole-pixel scroll offset.
        expectWithin(held, await measure(), 1.5);
    } finally {
        await page.context().close();
    }
});

it('keeps continuous rows aligned and gaps proportional when pinching out at DPR 2.25', async () => {
    const page = await lifecycle.browser.newPage({
        hasTouch: true,
        isMobile: true,
        viewport: { width: 360, height: 668 },
        deviceScaleFactor: 2.25,
    });
    try {
        const pdf = await PDFDocument.create();
        for (let index = 0; index < 6; index += 1) {
            pdf.addPage([640, 360]).drawText(`Page ${index + 1}`, { x: 40, y: 180, size: 30 });
        }
        await openPdfFromChooser(page, { name: 'r09.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const viewport = page.locator('[data-document-viewer-chassis-viewport]');
        await viewport.evaluate((element) => element.scrollTo(0, 0));
        await Promise.all([1, 2, 3, 4].map((number) => viewport.locator(`.page_container--rendered[data-page="${number}"]`).waitFor()));
        await waitForAnimationFrames(page, 3);
        const measure = () =>
            viewport.evaluate((element) => {
                const origin = element.getBoundingClientRect().top;
                return [1, 2, 3, 4].map((number) => {
                    const rect = element.querySelector(`.page_container[data-page="${number}"]`)!.getBoundingClientRect();
                    return { top: rect.top - origin, height: rect.height };
                });
            });
        const gaps = (rows: { top: number; height: number }[]) =>
            rows.slice(1).map((row, index) => row.top - rows[index]!.top - rows[index]!.height);
        const cdp = await page.context().newCDPSession(page);
        const touch = (type: 'touchStart' | 'touchMove', radius: number) =>
            cdp.send('Input.dispatchTouchEvent', {
                type,
                touchPoints: [
                    { x: 180 - radius, y: 100, id: 1 },
                    { x: 180 + radius, y: 100, id: 2 },
                ],
            });
        await touch('touchStart', 50);
        const moves: { top: number; height: number }[][] = [];
        for (let step = 1; step <= 32; step += 1) {
            await touch('touchMove', 50 + (42 - 50) * (step / 32));
            await waitForAnimationFrames(page, 1);
            moves.push(await measure());
        }
        await waitForAnimationFrames(page, 2);
        const held = await measure();
        for (const frame of moves) {
            for (const gap of gaps(frame)) {
                expect(Math.abs(gap - (20 * frame[0]!.height) / 360)).toBeLessThan(0.1);
            }
        }
        let frozen = 0;
        for (let index = 1; index < moves.length; index += 1) {
            if (Math.abs(moves[index]![3]!.height - moves[index - 1]![3]!.height) < 1e-4) {
                frozen += 1;
            }
        }
        expect(frozen).toBe(0);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await page.locator('#compact-bottom-chips-host').getByRole('button', { name: 'Fit Width' }).waitFor();
        await waitForAnimationFrames(page, 3);
        const settled = await measure();
        for (const [index, row] of settled.entries()) {
            // Release moves each row by less than one device pixel per preceding page (pre-fix drifted -9.6px by page 4).
            expect(Math.abs(row.height - held[index]!.height)).toBeLessThan(0.5);
            expect(Math.abs(row.top - held[index]!.top)).toBeLessThan(1.5);
        }
        for (const gap of gaps(settled)) {
            expect(Math.abs(gap - (20 * settled[0]!.height) / 360)).toBeLessThan(0.1);
        }
    } finally {
        await page.context().close();
    }
});

it('keeps a short PDF on screen during pinch and hands cancellation back to the viewer', async () => {
    const page = await lifecycle.browser.newPage({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 830 } });
    try {
        const pdf = await PDFDocument.create();
        pdf.addPage([612, 320]).drawText('A short page', { x: 32, y: 170 });
        await openPdfFromChooser(page, { name: 'short-page.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const sheet = page.locator('.page_container--rendered[data-page="1"]');
        const initial = (await sheet.boundingBox())!;
        const y = Math.round(initial.y + initial.height / 2);
        const cdp = await page.context().newCDPSession(page);
        const touches = (radius: number) => [
            { x: 195 - radius, y, id: 1 },
            { x: 195 + radius, y, id: 2 },
        ];
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: touches(40) });
        for (const radius of [60, 80, 100]) {
            await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: touches(radius) });
        }
        const preview = (await sheet.boundingBox())!;
        expect(preview.width / initial.width).toBeCloseTo(2.5, 1);
        expect(Math.abs(preview.y - initial.y)).toBeLessThan(2);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
        const released = (await sheet.boundingBox())!;
        expect(Math.abs(released.y - preview.y)).toBeLessThan(2);
        expect(Math.abs(released.width - preview.width)).toBeLessThan(2);
        expect(await sheet.evaluate((el: HTMLElement) => el.offsetWidth)).toEqual(Math.round(released.width));
    } finally {
        await page.close();
    }
});

it('keeps a pinch that starts during a one-finger scroll on the document', async () => {
    const page = await lifecycle.browser.newPage({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 830 } });
    try {
        const pdf = await PDFDocument.create();
        pdf.addPage([612, 2000]).drawText('Pinch during a scroll', { x: 48, y: 1200 });
        await openPdfFromChooser(page, { name: 'scroll.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const viewport = page.locator('[data-document-viewer-chassis-viewport]');
        const sheet = viewport.locator('.page_container--rendered[data-page="1"]');
        const originalWidth = await sheet.evaluate((el: HTMLElement) => el.offsetWidth);
        const cdp = await page.context().newCDPSession(page);
        const drag = async () => {
            const start = await viewport.evaluate((el) => el.scrollTop);
            await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 145, y: 500, id: 1 }] });
            for (let y = 490; y >= 450; y -= 10) {
                await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 145, y, id: 1 }] });
            }
            await expect.poll(() => viewport.evaluate((el) => el.scrollTop)).toBeGreaterThan(start);
        };
        await drag();
        // Native scroll is already underway. Touch moves can no longer be cancelled.
        for (let step = 0; step <= 10; step += 1) {
            const y = 450 - 7 * step;
            await cdp.send('Input.dispatchTouchEvent', {
                type: step === 0 ? 'touchStart' : 'touchMove',
                touchPoints: [
                    { x: 145 - 6 * step, y, id: 1 },
                    { x: 245 + 6 * step, y, id: 2 },
                ],
            });
        }
        await expect.poll(async () => (await sheet.boundingBox())!.width / originalWidth).toBeCloseTo(2.2, 1);
        expect(await sheet.evaluate((el: HTMLElement) => el.offsetWidth)).toBe(originalWidth);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await expect
            .poll(() => sheet.evaluate((el: HTMLElement) => el.offsetWidth).then((width) => width / originalWidth))
            .toBeCloseTo(2.2, 1);
        expect(await page.evaluate(() => window.visualViewport?.scale)).toBe(1);
        await drag();
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    } finally {
        await page.close();
    }
});

it('allows an already magnified browser to pinch back out over a document', async () => {
    const page = await lifecycle.browser.newPage({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 830 } });
    try {
        const pdf = await PDFDocument.create();
        pdf.addPage([612, 1400]).drawText('Browser', { x: 48, y: 1100 });
        await openPdfFromChooser(page, { name: 'magnified.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const sheet = page.locator('.page_container--rendered[data-page="1"]');
        const initial = (await sheet.boundingBox())!;
        const cdp = await page.context().newCDPSession(page);
        await cdp.send('Emulation.setPageScaleFactor', { pageScaleFactor: 2 });
        await expect.poll(() => page.evaluate(() => window.visualViewport?.scale)).toBe(2);
        await waitForAnimationFrames(page, 2);
        for (let step = 0; step <= 12; step += 1) {
            const radius = 80 - step * 5;
            await cdp.send('Input.dispatchTouchEvent', {
                type: step === 0 ? 'touchStart' : 'touchMove',
                touchPoints: [
                    { x: 95 - radius, y: 230, id: 1 },
                    { x: 95 + radius, y: 230, id: 2 },
                ],
            });
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await expect.poll(() => page.evaluate(() => window.visualViewport?.scale ?? 1)).toBeLessThan(1.1);
        expect((await sheet.boundingBox())!.width).toBe(initial.width);
    } finally {
        await page.close();
    }
});

it('keeps the Android app menu at normal scale and allows browser Start pinch magnification', async () => {
    const context = await lifecycle.browser.newContext({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 830 } });
    try {
        const page = await context.newPage();
        await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
        await page.getByRole('button', { name: 'Open File', exact: true }).first().waitFor();
        const cdp = await context.newCDPSession(page);
        async function pinch(startRadius: number, endRadius: number) {
            for (let step = 0; step <= 20; step += 1) {
                const radius = startRadius + ((endRadius - startRadius) * step) / 20;
                await cdp.send('Input.dispatchTouchEvent', {
                    type: step === 0 ? 'touchStart' : 'touchMove',
                    touchPoints: [
                        { x: 195 - radius, y: 350, id: 1 },
                        { x: 195 + radius, y: 350, id: 2 },
                    ],
                });
            }
            await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        }
        // The APK smoke checks the shipped root policy. Exercise it here with
        // the same native touch sequence that must still zoom a browser page.
        expect(await page.evaluate(() => document.documentElement.hasAttribute('data-android-app'))).toBe(false);
        await page.evaluate(() => document.documentElement.setAttribute('data-android-app', ''));
        await page.getByRole('button', { name: 'Menu', exact: true }).click();
        await page.getByRole('menuitem', { name: 'Settings', exact: true }).waitFor();
        await pinch(35, 175);
        await waitForAnimationFrames(page, 2);
        expect(await page.evaluate(() => window.visualViewport?.scale)).toBe(1);
        await page.getByRole('button', { name: 'Close', exact: true }).click();
        await page.getByRole('menu').waitFor({ state: 'hidden' });
        await page.evaluate(() => document.documentElement.removeAttribute('data-android-app'));

        await pinch(35, 175);
        await expect.poll(() => page.evaluate(() => window.visualViewport?.scale ?? 1)).toBeGreaterThanOrEqual(2);
        await pinch(175, 35);
        await expect.poll(() => page.evaluate(() => window.visualViewport?.scale ?? 1)).toBeLessThan(1.1);
    } finally {
        await context.close();
    }
});

it('keeps mixed-width pages horizontally centered and bounded through mobile touch pinch gestures', async () => {
    const context = await lifecycle.browser.newContext({
        hasTouch: true,
        isMobile: true,
        viewport: {
            width: 360,
            height: 780,
        },
    });
    const page = await context.newPage();
    const problems = collectConsoleProblems(page);
    try {
        await page.addInitScript(() => {
            // Sandboxed dev-tool frames have no sessionStorage; only the viewer needs the picker fixture.
            if (window !== window.top) {
                return;
            }
            Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
            Reflect.set(window, 'showSaveFilePicker', undefined);
            window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
        });
        await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
        await waitForOpenFileReady(page);
        keepFileChooserInterceptionEnabled(page);

        const pdf = await PDFDocument.create();
        const pageSizes: ReadonlyArray<[number, number]> = [
            [450, 700], // page 1: narrow
            [560, 800], // page 2: slightly wider
            [656, 700], // page 3: median width, so page 5 still sets Fit Width at exactly twice the median
            [920, 1_100], // page 4: medium portrait above wide landscape
            [1_312, 900], // page 5: wide landscape
        ];
        for (const [width, height] of pageSizes) {
            const pdfPage = pdf.addPage([width, height]);
            pdfPage.drawRectangle({
                x: 24,
                y: 24,
                width: width - 48,
                height: height - 48,
                borderWidth: 4,
            });
        }
        const pdfBytes = Buffer.from(await pdf.save());

        const chooserPromise = page.waitForEvent('filechooser');
        await page
            .getByRole('button', {
                name: 'Open File',
                exact: true,
            })
            .first()
            .click();
        const chooser = await chooserPromise;
        await chooser.setFiles({
            name: 'mixed-widths-pinch.pdf',
            mimeType: 'application/pdf',
            buffer: pdfBytes,
        });
        await page.locator('.page_container--rendered canvas').first().waitFor({
            state: 'visible',
            timeout: 30_000,
        });
        await settleActiveOpen(page);

        const dispatchPinch = async (steps: Array<{ span: number; cx: number; cy: number }>) => {
            await page.evaluate(async (pinchSteps) => {
                const viewport = document.querySelector<HTMLElement>(
                    '.workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]',
                );
                if (!viewport) {
                    throw new Error('Expected active viewport');
                }
                const rect = viewport.getBoundingClientRect();
                const target =
                    viewport.querySelector<HTMLElement>('.page_container[data-page="1"]') ??
                    viewport.querySelector<HTMLElement>('.page_container') ??
                    viewport;
                const nextFrame = () =>
                    new Promise<void>((resolve) => {
                        requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
                    });
                const makeTouches = (step: { span: number; cx: number; cy: number }) => {
                    const x = rect.left + step.cx;
                    const y = rect.top + step.cy;
                    const half = step.span / 2;
                    return [
                        new Touch({ identifier: 1, target, clientX: x - half, clientY: y, pageX: x - half, pageY: y }),
                        new Touch({ identifier: 2, target, clientX: x + half, clientY: y, pageX: x + half, pageY: y }),
                    ];
                };
                const startTouches = makeTouches(pinchSteps[0]!);
                target.dispatchEvent(
                    new TouchEvent('touchstart', {
                        bubbles: true,
                        cancelable: true,
                        touches: startTouches,
                        targetTouches: startTouches,
                        changedTouches: startTouches,
                    }),
                );
                for (let index = 1; index < pinchSteps.length; index += 1) {
                    const moveTouches = makeTouches(pinchSteps[index]!);
                    target.dispatchEvent(
                        new TouchEvent('touchmove', {
                            bubbles: true,
                            cancelable: true,
                            touches: moveTouches,
                            targetTouches: moveTouches,
                            changedTouches: moveTouches,
                        }),
                    );
                    await nextFrame();
                }
                target.dispatchEvent(
                    new TouchEvent('touchend', {
                        bubbles: true,
                        cancelable: true,
                        touches: [],
                        targetTouches: [],
                        changedTouches: makeTouches(pinchSteps.at(-1)!),
                    }),
                );
                await nextFrame();
            }, steps);
        };

        const measureGeometry = async () =>
            page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>(
                    '.workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]',
                );
                if (!viewport) {
                    throw new Error('Expected active viewport');
                }
                const vpRect = viewport.getBoundingClientRect();
                const pages: Record<number, { left: number; right: number; width: number; centerX: number }> = {};
                for (const el of viewport.querySelectorAll<HTMLElement>('.page_container[data-page]')) {
                    const num = Number(el.dataset.page);
                    const r = el.getBoundingClientRect();
                    if (r.width > 0 && r.height > 0) {
                        pages[num] = {
                            left: r.left - vpRect.left,
                            right: r.right - vpRect.left,
                            width: r.width,
                            centerX: r.left - vpRect.left + r.width / 2,
                        };
                    }
                }
                return {
                    clientWidth: viewport.clientWidth,
                    scrollWidth: viewport.scrollWidth,
                    scrollLeft: viewport.scrollLeft,
                    overflowX: getComputedStyle(viewport).overflowX,
                    zoomText: document.querySelector('[data-testid="zoom-dropdown-trigger"]')?.textContent?.trim() ?? '',
                    pages,
                };
            });

        // 1) Pinch in on narrow pages 1-2 with lateral finger drift while they still fit in 360px
        //    (off-screen page 5 already makes scrollWidth > clientWidth).
        await dispatchPinch([
            { span: 80, cx: 180, cy: 260 },
            { span: 110, cx: 150, cy: 260 },
            { span: 140, cx: 130, cy: 260 },
            { span: 160, cx: 120, cy: 260 },
        ]);
        await expect
            .poll(async () => {
                const m = await measureGeometry();
                return (
                    m.scrollWidth > m.clientWidth &&
                    m.overflowX === 'hidden' &&
                    m.pages[1] !== undefined &&
                    m.pages[2] !== undefined &&
                    Math.abs(m.pages[1].centerX - m.clientWidth / 2) <= 2 &&
                    Math.abs(m.pages[2].centerX - m.clientWidth / 2) <= 2
                );
            })
            .toBe(true);

        // 2) Pinch further so page 2 overflows 360px while page 1 remains narrower and off-screen page 5 is much wider.
        await dispatchPinch([
            { span: 100, cx: 180, cy: 280 },
            { span: 135, cx: 120, cy: 280 },
            { span: 165, cx: 80, cy: 280 },
        ]);
        await expect
            .poll(async () => {
                const m = await measureGeometry();
                return (
                    m.pages[1] !== undefined &&
                    m.pages[2] !== undefined &&
                    Math.abs(m.pages[1].centerX - m.pages[2].centerX) <= 2 &&
                    m.pages[2].left <= 22 &&
                    m.pages[2].right >= m.clientWidth - 22
                );
            })
            .toBe(true);

        // 3) Scroll to pages 4 & 5 (narrow page 4 directly above wide page 5), zoom out to fit, then pinch in and out.
        await page.evaluate(() => {
            const viewport = document.querySelector<HTMLElement>(
                '.workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]',
            );
            const page5 = viewport?.querySelector<HTMLElement>('.page_container[data-page="5"]');
            if (viewport && page5) {
                viewport.scrollTop = Math.max(0, page5.offsetTop - 220);
            }
        });
        await expect
            .poll(async () => {
                const m = await measureGeometry();
                return m.pages[4] !== undefined && m.pages[5] !== undefined;
            })
            .toBe(true);
        // Pinch out back to minimum (25% / fit-width).
        await dispatchPinch([
            { span: 240, cx: 180, cy: 300 },
            { span: 140, cx: 180, cy: 300 },
            { span: 60, cx: 180, cy: 300 },
        ]);
        // Now pinch in on page 4 + page 5 so page 5 overflows while page 4 is narrower.
        await dispatchPinch([
            { span: 80, cx: 180, cy: 300 },
            { span: 115, cx: 180, cy: 300 },
            { span: 145, cx: 180, cy: 300 },
        ]);
        await expect
            .poll(async () => {
                const m = await measureGeometry();
                return (
                    m.pages[4] !== undefined &&
                    m.pages[5] !== undefined &&
                    m.pages[5].width > m.clientWidth &&
                    Math.abs(m.pages[4].centerX - m.pages[5].centerX) <= 2
                );
            })
            .toBe(true);

        // Pinch partway back out and verify page 4 stays centered above page 5 (never stuck on the left edge).
        await dispatchPinch([
            { span: 160, cx: 180, cy: 300 },
            { span: 120, cx: 180, cy: 300 },
        ]);
        await expect
            .poll(async () => {
                const m = await measureGeometry();
                return m.pages[4] !== undefined && m.pages[5] !== undefined && Math.abs(m.pages[4].centerX - m.pages[5].centerX) <= 2;
            })
            .toBe(true);
        expect(problems).toEqual([]);
    } finally {
        await context.close();
    }
});

it('preserves native mobile text selection helpers and overlay accessibility on touch viewports', async () => {
    const context = await lifecycle.browser.newContext({
        viewport: {
            width: 412,
            height: 915,
        },
        hasTouch: true,
        isMobile: true,
    });
    const page = await context.newPage();
    const problems = collectConsoleProblems(page);
    try {
        await page.addInitScript(() => {
            // Sandboxed dev-tool frames have no sessionStorage; only the viewer needs the picker fixture.
            if (window !== window.top) {
                return;
            }
            Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
            window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
        });
        await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
        await waitForOpenFileReady(page);
        keepFileChooserInterceptionEnabled(page);

        // Start page exposes a proper heading hierarchy (h1 -> h2) and avoids nested <main> landmarks.
        const startA11y = await page.evaluate(() => ({
            hasH1: document.querySelector('h1') !== null,
            recentHeadingTag: document.querySelector('.recent-title')?.tagName ?? null,
            nestedMains: document.querySelectorAll('main main').length,
        }));
        expect(startA11y).toEqual({
            hasH1: true,
            recentHeadingTag: 'H2',
            nestedMains: 0,
        });

        const visibleMain = page.getByRole('main');
        expect(await visibleMain.count()).toBe(1);
        expect(await visibleMain.getByRole('heading', { name: 'Start', exact: true }).count()).toBe(1);

        // Switch Start section to Settings and confirm no nested <main> landmark is mounted.
        // On a phone Settings is in the app menu, as Combine is; Back returns to Recent.
        await page.getByRole('button', { name: 'Menu', exact: true }).click();
        await page.getByRole('menuitem', { name: 'Settings', exact: true }).click();
        await page.locator('.settings-grid').waitFor({
            state: 'visible',
            timeout: 15_000,
        });
        expect(await page.evaluate(() => document.querySelectorAll('main main').length)).toBe(0);
        const settingsTargets = [
            page.locator('#settings-author'),
            page.locator('.settings-select-trigger').first(),
            page.locator('.settings-choice-group [data-slot="item"]').first(),
            page.locator('.settings-swatch').first(),
            page.locator('.settings-privacy-link'),
            page.locator('.settings-section-title.is-toggle'),
        ];
        for (const target of settingsTargets) {
            await target.scrollIntoViewIfNeeded();
            expect(await target.isVisible()).toBe(true);
            expect((await target.boundingBox())!.height).toBeGreaterThanOrEqual(48);
        }
        expect((await page.locator('.settings-swatch').first().boundingBox())!.width).toBeGreaterThanOrEqual(48);
        const selectedValue = page.locator('.settings-select-trigger').first().locator('[data-slot="value"]').first();
        expect(await selectedValue.count()).toBe(1);
        expect(
            await selectedValue.evaluate(
                (element) => element.scrollWidth <= element.clientWidth + 1 && element.scrollHeight <= element.clientHeight + 1,
            ),
        ).toBe(true);
        expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);

        // Open a text PDF fixture on mobile.
        const chooserPromise = page.waitForEvent('filechooser');
        await page
            .getByRole('button', {
                name: 'Open File',
                exact: true,
            })
            .first()
            .click();
        const chooser = await chooserPromise;
        await chooser.setFiles(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'));

        await page.locator('.page_container--rendered .text-layer span').first().waitFor({
            state: 'attached',
            timeout: 30_000,
        });
        await settleActiveOpen(page);

        // Touch long-press on PDF text must NOT cancel contextmenu (which hides Android
        // selection handles and copy/share helpers) and must NOT open the desktop menu
        // or activate the mouse-only `.selecting` sentinel.
        const touchResult = await page.evaluate(() => {
            const span = document.querySelector<HTMLElement>('.page_container--rendered .text-layer span');
            if (!span) {
                throw new Error('Missing rendered PDF text span');
            }
            const layer = span.closest<HTMLElement>('.text-layer')!;
            const rect = span.getBoundingClientRect();
            const cx = rect.left + Math.max(2, rect.width / 2);
            const cy = rect.top + Math.max(2, rect.height / 2);

            span.dispatchEvent(
                new PointerEvent('pointerdown', {
                    bubbles: true,
                    cancelable: true,
                    pointerType: 'touch',
                    pointerId: 11,
                    isPrimary: true,
                    clientX: cx,
                    clientY: cy,
                }),
            );
            const range = document.createRange();
            range.selectNodeContents(span);
            const selection = document.getSelection();
            selection?.removeAllRanges();
            selection?.addRange(range);
            document.dispatchEvent(new Event('selectionchange'));

            const contextMenu = new PointerEvent('contextmenu', {
                bubbles: true,
                cancelable: true,
                pointerType: 'touch',
                pointerId: 11,
                clientX: cx,
                clientY: cy,
            });
            span.dispatchEvent(contextMenu);

            return {
                defaultPrevented: contextMenu.defaultPrevented,
                hasSelectingClass: layer.classList.contains('selecting'),
                selectedText: selection?.toString().trim() ?? '',
                userSelect: getComputedStyle(span).userSelect,
            };
        });
        expect(touchResult.defaultPrevented).toBe(false);
        expect(touchResult.hasSelectingClass).toBe(false);
        expect(touchResult.selectedText.length).toBeGreaterThan(0);
        expect(touchResult.userSelect).toBe('text');
        expect(await page.locator('.annotation-context-menu').count()).toBe(0);

        // Desktop mouse right-click STILL opens the custom annotation context menu.
        const mouseContextPrevented = await page.evaluate(() => {
            const span = document.querySelector<HTMLElement>('.page_container--rendered .text-layer span')!;
            const rect = span.getBoundingClientRect();
            const contextMenu = new PointerEvent('contextmenu', {
                bubbles: true,
                cancelable: true,
                pointerType: 'mouse',
                button: 2,
                clientX: rect.left + 4,
                clientY: rect.top + 4,
            });
            span.dispatchEvent(contextMenu);
            return contextMenu.defaultPrevented;
        });
        expect(mouseContextPrevented).toBe(true);
        await page.locator('.annotation-context-menu').waitFor({
            state: 'visible',
            timeout: 10_000,
        });
        await page.keyboard.press('Escape');
        await page.locator('.annotation-context-menu').waitFor({
            state: 'hidden',
            timeout: 10_000,
        });

        // Mobile overlay sidebar exposes dialog semantics, traps Tab/Shift+Tab across visible stops only, and dismisses on Escape.
        await page.getByRole('button', { name: 'More tools' }).click();
        await page
            .getByRole('menuitemcheckbox', { name: 'Pages and bookmarks' })
            .or(page.getByRole('menuitem', { name: 'Pages and bookmarks' }))
            .click();
        const sidebarDialog = page.locator('.sidebar-wrapper[role="dialog"][aria-modal="true"]');
        await sidebarDialog.waitFor({
            state: 'visible',
            timeout: 10_000,
        });
        await expect.poll(() => page.evaluate(() => document.activeElement?.classList.contains('sidebar-close') ?? false)).toBe(true);
        await page.keyboard.press('Shift+Tab');
        const afterShiftTab = await page.evaluate(() => {
            const dialog = document.querySelector<HTMLElement>('.sidebar-wrapper[role="dialog"]');
            const active = document.activeElement as HTMLElement | null;
            return {
                insideDialog: Boolean(dialog && active && dialog.contains(active)),
                isVisible: Boolean(active?.checkVisibility({ checkVisibilityCSS: true })),
                isCloseButton: active?.classList.contains('sidebar-close') ?? false,
            };
        });
        expect(afterShiftTab).toEqual({
            insideDialog: true,
            isVisible: true,
            isCloseButton: false,
        });
        await page.keyboard.press('Tab');
        expect(await page.evaluate(() => document.activeElement?.classList.contains('sidebar-close') ?? false)).toBe(true);
        await page.keyboard.press('Escape');
        await sidebarDialog.waitFor({
            state: 'hidden',
            timeout: 10_000,
        });

        // Mobile crop overlay prevents scroll-hijacking (touch-action: none); the mode bar under the page has a tappable Cancel.
        await page.getByRole('button', { name: 'More tools' }).click();
        await page.getByRole('menuitem', { name: 'Pages', exact: true }).click();
        await page.getByRole('menuitem', { name: 'Crop Pages' }).click();
        const cropOverlay = page.locator('.crop-overlay.is-active');
        await cropOverlay.waitFor({
            state: 'visible',
            timeout: 10_000,
        });
        expect(await cropOverlay.evaluate((element) => getComputedStyle(element).touchAction)).toBe('none');
        expect(await cropOverlay.getByRole('button', { name: 'Cancel' }).isVisible()).toBe(false);
        const cropCancel = page.locator('#compact-bottom-modebar-host').getByRole('button', { name: 'Cancel', exact: true });
        expect((await cropCancel.boundingBox())!.height).toBeGreaterThanOrEqual(48);
        await cropCancel.click();
        await cropOverlay.waitFor({
            state: 'hidden',
            timeout: 10_000,
        });

        expect(problems).toEqual([]);
    } finally {
        await context.close();
    }
});

it.each([
    { width: 320, height: 720 },
    { width: 390, height: 844 },
    { width: 844, height: 390 },
])('keeps reader commands reachable in the compact $width×$height shell', async (viewport) => {
    const context = await lifecycle.browser.newContext({ viewport, hasTouch: true, isMobile: true, reducedMotion: 'reduce' });
    if (viewport.width === 320) {
        await context.addInitScript(
            ({ site }) => {
                if (window === window.top && location.origin === site && localStorage.getItem('evb-viewer:browser:settings') === null) {
                    localStorage.setItem(
                        'evb-viewer:browser:settings',
                        JSON.stringify({
                            version: 2,
                            authorName: 'User',
                            theme: 'light',
                            locale: 'en',
                            defaultZoomPreset: 'fit-width',
                            defaultViewMode: 'single',
                            defaultContinuousScroll: true,
                            defaultAnnotationColor: '#ffd400',
                            uiScale: 'large',
                        }),
                    );
                }
            },
            { site: lifecycle.origin },
        );
    }
    try {
        const page = await context.newPage();
        const pdf = await PDFDocument.create();
        for (let i = 0; i < 4; i += 1) {
            pdf.addPage([612, 792]).drawText('Compact reader search fixture', { x: 50, y: 700, size: 16 });
        }
        await openPdfFromChooser(page, { name: 'compact-reader.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const toolbar = page.locator('.editor-global-toolbar-shell');
        const reader = page.locator('[data-document-viewer-chassis-viewport]').first();
        const chip = page.getByRole('button', { name: 'Jump to page' });

        expect(await page.locator('html').getAttribute('data-shell-runtime')).toBe('browser');
        const toolbarHeight = await toolbar.evaluate((element) => element.getBoundingClientRect().height);
        if (viewport.width === 320) {
            expect(toolbarHeight).toBe(55);
        } else {
            expect(toolbarHeight).toBe(48);
        }
        expect(await toolbar.evaluate((element) => getComputedStyle(element).transitionDuration)).toBe('0s');
        expect(await page.locator('.editor-global-status-row').isVisible()).toBe(false);
        expect(await page.locator('.tab-bar').first().isVisible()).toBe(false);
        await page.getByRole('button', { name: 'Menu', exact: true }).click();
        await page.getByRole('menuitem', { name: 'Settings', exact: true }).waitFor();
        expect(await page.getByRole('menuitem', { name: 'Updates', exact: true }).count()).toBe(0);
        expect(await page.getByRole('menuitem', { name: 'Save', exact: true }).count()).toBe(0);
        await page.keyboard.press('Escape');
        await page.getByRole('menu').waitFor({ state: 'hidden' });

        const moreTools = page.getByRole('button', { name: 'More tools' });
        await moreTools.focus();
        await page.keyboard.press('Enter');
        const overflowMenu = page.getByRole('menu');
        await overflowMenu.waitFor();
        await page.keyboard.press('End');
        await expect
            .poll(() =>
                overflowMenu.evaluate((menu) => {
                    const enabled = Array.from(menu.querySelectorAll<HTMLElement>('[role="menuitem"]')).filter(
                        (item) => item.getAttribute('aria-disabled') !== 'true',
                    );
                    const last = enabled.at(-1);
                    const focused = document.activeElement;
                    if (!last || focused !== last) {
                        return false;
                    }
                    const rect = last.getBoundingClientRect();
                    const bounds = menu.getBoundingClientRect();
                    return rect.top >= bounds.top - 1 && rect.bottom <= bounds.bottom + 1;
                }),
            )
            .toBe(true);
        await page.keyboard.press('Escape');
        await overflowMenu.waitFor({ state: 'hidden' });
        await expect.poll(() => moreTools.evaluate((element) => element === document.activeElement)).toBe(true);

        await page.getByRole('button', { name: 'Find...' }).click();
        const search = page.locator('#editor-global-search-host input');
        expect((await search.boundingBox())!.height).toBeGreaterThanOrEqual(48);
        expect((await search.boundingBox())!.width).toBeGreaterThanOrEqual(48);
        expect(await search.evaluate((element) => element === document.activeElement)).toBe(true);
        await search.fill('Compact reader');
        await search.press('Enter');
        await expect.poll(() => page.locator('#editor-global-search-host output').textContent(), { timeout: 20_000 }).toBe('1 / 4');
        expect((await search.boundingBox())!.width).toBeGreaterThanOrEqual(160);
        const next = page.getByRole('button', { name: 'Next match', exact: true });
        const previous = page.getByRole('button', { name: 'Previous match', exact: true });
        await next.focus();
        expect(await next.evaluate((element) => element === document.activeElement)).toBe(true);
        await next.tap();
        await expect.poll(() => page.locator('#editor-global-search-host output').textContent()).toBe('2 / 4');
        await previous.focus();
        expect(await previous.evaluate((element) => element === document.activeElement)).toBe(true);
        await previous.tap();
        await expect.poll(() => page.locator('#editor-global-search-host output').textContent()).toBe('1 / 4');
        expect(await page.locator('.sidebar-wrapper[aria-modal="true"]').count()).toBe(0);
        await search.fill('does not exist in this document');
        await search.press('Enter');
        await expect
            .poll(() => page.locator('#editor-global-search-host output').textContent(), { timeout: 20_000 })
            .toBe('No results found');
        const noResults = page.locator('#editor-global-search-host output');
        expect(await noResults.innerText()).toBe('No results found');
        expect(await noResults.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
        await page.getByRole('button', { name: 'Close search', exact: true }).click();

        const before = await reader.boundingBox();
        await chip.click();
        const jumpDialog = page.getByRole('dialog', { name: 'Jump to page' });
        const pageInput = jumpDialog.getByRole('textbox', { name: 'Jump to page' });
        expect(await pageInput.getAttribute('inputmode')).toBe('numeric');
        await pageInput.fill('0');
        await jumpDialog.getByRole('button', { name: 'Jump to page' }).click();
        expect(await jumpDialog.getByRole('alert').textContent()).toBe('Enter a page number from 1 to 4.');
        expect(await pageInput.evaluate((element) => element === document.activeElement)).toBe(true);
        await pageInput.fill('3');
        await jumpDialog.getByRole('button', { name: 'Jump to page' }).click();
        await expect.poll(() => chip.textContent()).toContain('3 / 4');
        expect(await chip.getAttribute('aria-label')).toContain('3 / 4');
        expect(await reader.boundingBox()).toEqual(before);

        await page.getByRole('button', { name: 'More tools' }).click();
        await page.getByRole('menuitem', { name: 'Annotate' }).click();
        const tools = page.getByRole('dialog', { name: 'Annotate' });
        await tools.waitFor();
        for (const button of await tools.locator('.compact-tool-grid button').all()) {
            const box = await button.boundingBox();
            expect(box!.width).toBeGreaterThanOrEqual(48);
            expect(box!.height).toBeGreaterThanOrEqual(48);
            expect(box!.x).toBeGreaterThanOrEqual(0);
            expect(box!.x + box!.width).toBeLessThanOrEqual(viewport.width);
        }
        await tools.getByRole('button', { name: 'Draw', exact: true }).click();
        await tools.waitFor({ state: 'hidden' });
        const annotationSurface = page.locator('.page_container[data-page="3"] [data-placement-tool="draw"]');
        await annotationSurface.waitFor();
        const annotationBox = (await annotationSurface.boundingBox())!;
        const startX = annotationBox.x + 64;
        const startY = Math.max(76, annotationBox.y + 84);
        await page.mouse.move(startX, startY);
        await page.mouse.down();
        await page.mouse.move(startX + 80, startY + 32, { steps: 9 });
        await page.mouse.up();
        const modeBar = page.locator('#compact-bottom-modebar-host');
        const undo = modeBar.getByRole('button', { name: 'Undo', exact: true });
        await expect.poll(() => undo.isEnabled()).toBe(true);
        await undo.click();
        await modeBar.getByRole('button', { name: 'Style', exact: true }).click();
        const styleDialog = page.getByRole('dialog', { name: 'Style' });
        await styleDialog.waitFor();
        await page.keyboard.press('Escape');
        await styleDialog.waitFor({ state: 'hidden' });
        await page.getByRole('button', { name: 'Done', exact: true }).click();
        expect(await page.locator('#compact-bottom-modebar-host').textContent()).toBe('');

        if (viewport.width === 390) {
            await chip.click();
            await jumpDialog.getByRole('button', { name: 'First Page' }).click();
            await expect.poll(() => chip.textContent()).toContain('1 / 4');
            const viewportBox = (await reader.boundingBox())!;
            const monitor = await reader.evaluateHandle((element) => {
                const samples = { count: 0 };
                let initial = true;
                const observer = new ResizeObserver(() => {
                    if (initial) {
                        initial = false;
                    } else {
                        samples.count += 1;
                    }
                });
                observer.observe(element);
                return { samples, disconnect: () => observer.disconnect() };
            });
            await page.mouse.move(viewportBox.x + viewportBox.width / 2, viewportBox.y + viewportBox.height / 2);
            await page.mouse.wheel(0, 125);
            await expect.poll(() => reader.evaluate((element) => element.scrollTop)).toBeGreaterThan(50);
            await page.mouse.wheel(0, 125);
            await page.locator('.editor-global-toolbar-shell.is-immersive-chrome-hidden').waitFor();
            await expect
                .poll(() =>
                    page
                        .getByRole('main')
                        .getByRole('heading', { level: 1, name: /compact-reader/ })
                        .count(),
                )
                .toBe(1);
            expect(await reader.boundingBox()).toEqual(viewportBox);
            await page.mouse.wheel(0, -700);
            await page.locator('.editor-global-toolbar-shell.is-immersive-chrome-hidden').waitFor({ state: 'detached' });
            expect(await reader.boundingBox()).toEqual(viewportBox);
            expect(
                await monitor.evaluate(({ samples, disconnect }) => {
                    disconnect();
                    return samples.count;
                }),
            ).toBe(0);
            await monitor.dispose();

            await page.getByRole('button', { name: 'More tools' }).click();
            await page.getByRole('menuitem', { name: 'View', exact: true }).click();
            await page.getByRole('menuitem', { name: 'Zoom In', exact: true }).click();
            const fitWidth = page.locator('#compact-bottom-chips-host').getByRole('button', { name: 'Fit Width' });
            await fitWidth.waitFor();
            expect(await fitWidth.getAttribute('aria-label')).toContain((await fitWidth.innerText()).trim());
            expect(await fitWidth.textContent()).toMatch(/\d+%/u);
            await fitWidth.click();
            await fitWidth.waitFor({ state: 'hidden' });

            await page.getByRole('button', { name: 'More tools' }).click();
            await page.getByRole('menuitemcheckbox', { name: 'Review text' }).click();
            await page.locator('.review').waitFor();
            await page.getByRole('radio', { name: 'Page', exact: true }).click();
            await reader.waitFor();
            const readingArea = page.locator('.reading-area.is-compact-review');
            expect((await reader.boundingBox())!.height).toBeGreaterThan((await readingArea.boundingBox())!.height * 0.8);
            await page.getByRole('radio', { name: 'Text', exact: true }).click();
            await page.locator('.review').waitFor();
            await page.getByRole('button', { name: 'More tools' }).click();
            await page.getByRole('menuitem', { name: 'Pages', exact: true }).click();
            await page.getByRole('menuitem', { name: 'Crop Pages' }).click();
            await reader.waitFor();
            const cropOverlay = page.locator('.crop-overlay.is-active');
            await cropOverlay.waitFor();
            // A phone's crop hint and Cancel live in the mode bar under the page.
            await page.locator('#compact-bottom-modebar-host').getByRole('button', { name: 'Cancel', exact: true }).click();
            await cropOverlay.waitFor({ state: 'hidden' });
            await page.getByRole('radio', { name: 'Text', exact: true }).click();
            await page.locator('.review').waitFor();
            await page.getByRole('button', { name: 'More tools' }).click();
            await page.getByRole('menuitem', { name: 'Annotate' }).click();
            await page.getByRole('button', { name: 'Draw', exact: true }).click();
            await page.locator('.review').waitFor({ state: 'hidden' });
            await reader.waitFor();
            await page.locator('#compact-bottom-modebar-host').getByRole('button', { name: 'Draw' }).waitFor();
            await page.getByRole('button', { name: 'Done', exact: true }).click();
            await page.locator('#compact-bottom-modebar-host .compact-mode-bar').waitFor({ state: 'hidden' });
        }
    } finally {
        await context.close();
    }
});

it('keeps compact reader commands and OCR settings usable on a narrow touch screen', async () => {
    const context = await lifecycle.browser.newContext({
        viewport: { width: 360, height: 786 },
        hasTouch: true,
        isMobile: true,
        locale: 'en-US',
        reducedMotion: 'reduce',
    });
    try {
        const page = await context.newPage();
        const pdf = await PDFDocument.create();
        pdf.addPage([612, 792]);
        pdf.addPage([612, 792]);
        await openPdfFromChooser(page, { name: 'mobile-ocr.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        await page.getByRole('button', { name: 'More tools', exact: true }).tap();
        for (const name of ['Clean up scan…', 'Recognize text (OCR)…']) {
            const item = page.getByRole('menuitem', { name, exact: true });
            await item.waitFor();
            const geometry = await item.evaluate((element) => {
                const box = element.getBoundingClientRect();
                const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
                return { top: box.top, bottom: box.bottom, height: window.innerHeight, hit: hit !== null && element.contains(hit) };
            });
            expect(geometry.top).toBeGreaterThanOrEqual(0);
            expect(geometry.bottom).toBeLessThanOrEqual(geometry.height);
            expect(geometry.hit).toBe(true);
        }
        const readLabels = () =>
            page.locator('.overflow-menu-label').evaluateAll((elements) =>
                elements.map((element) => ({
                    text: element.textContent?.trim(),
                    fits: element.scrollWidth <= element.clientWidth + 1,
                })),
            );
        const labelDetails = await readLabels();
        const searchTools = page.getByRole('textbox', { name: 'Search tools', exact: true });
        expect((await searchTools.boundingBox())!.height).toBeGreaterThanOrEqual(48);
        await searchTools.fill('Find');
        await page.getByRole('menuitem', { name: 'Find...', exact: true }).tap();
        const find = page.getByRole('searchbox', { name: 'Find...', exact: true });
        await find.waitFor();
        // Typing should reach the document search without a second tap to focus it.
        await page.keyboard.type('folio');
        expect(await find.inputValue()).toBe('folio');
        await page.getByRole('button', { name: 'Close search', exact: true }).tap();
        await page.getByRole('button', { name: 'More tools', exact: true }).tap();
        await searchTools.fill('view zoom in');
        const zoom = page.getByRole('menuitem', { name: 'Zoom In', exact: true });
        await zoom.waitFor();
        expect(await page.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).count()).toBe(0);
        await searchTools.press('Enter');
        await expect.poll(() => zoom.evaluate((button) => button === document.activeElement)).toBe(true);
        await page.keyboard.press('Escape');
        await expect.poll(() => searchTools.inputValue()).toBe('');
        await page.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).waitFor();
        // Edit and Pages are pages of their own on a phone; Back returns to the tools.
        for (const section of ['Edit', 'Pages']) {
            await page.getByRole('menuitem', { name: section, exact: true }).tap();
            await page.getByRole('dialog', { name: section, exact: true }).waitFor();
            labelDetails.push(...(await readLabels()));
            await page.getByRole('button', { name: 'Back', exact: true }).tap();
            await page.getByRole('dialog', { name: 'More tools', exact: true }).waitFor();
            const trigger = page.getByRole('menuitem', { name: section, exact: true });
            await expect.poll(() => trigger.evaluate((button) => button === document.activeElement)).toBe(true);
        }
        for (const text of ['Paste Image from Clipboard', 'Rotate Clockwise', 'Rotate Counterclockwise']) {
            expect(labelDetails.some((label) => label.text === text)).toBe(true);
        }
        expect(labelDetails.every((label) => label.fits)).toBe(true);
        await page.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).tap();
        const dialog = page.getByRole('dialog', { name: 'Recognize text' });
        await dialog.waitFor();
        await expect.poll(() => dialog.getByRole('combobox', { name: 'Pages', exact: true }).count()).toBe(1);
        await expect.poll(() => dialog.getByRole('combobox', { name: 'Existing text', exact: true }).count()).toBe(1);
        expect(await dialog.locator('.ocr-document').innerText()).toContain('mobile-ocr.pdf');
        await setViewportSizeAndSettle(page, { width: 320, height: 786 });
        await dialog.locator('.language-summary').tap();
        const languageDialog = page.getByRole('dialog', { name: 'Recognition languages', exact: true });
        await languageDialog.waitFor();
        const languageBack = languageDialog.getByRole('button', { name: 'Back', exact: true });
        await expect.poll(async () => (await languageBack.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(48);
        expect(
            await languageDialog
                .getByRole('textbox', { name: 'Search by language or code' })
                .evaluate((el) => document.activeElement === el),
        ).toBe(false);
        await setViewportSizeAndSettle(page, { width: 320, height: 480 });
        expect(await languageDialog.locator('.language-picker-list').evaluate((el) => getComputedStyle(el).overflowY)).toBe('auto');
        const german = languageDialog.locator('[data-language-code="deu"] .language-choice');
        expect(await german.evaluate((element) => element.getBoundingClientRect().height)).toBeGreaterThanOrEqual(48);
        await german.tap();
        const removeGerman = languageDialog.getByRole('button', { name: 'Remove German', exact: true });
        expect((await removeGerman.boundingBox())!.height).toBeGreaterThanOrEqual(48);
        expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
        await dialog.waitFor();
        expect(await dialog.locator('.language-summary').textContent()).not.toContain('German');
        await setViewportSizeAndSettle(page, { width: 320, height: 786 });
        await dialog.locator('.recognition-toggle').tap();
        const options = page.getByRole('dialog', { name: 'Recognition options' });
        const mode = options.getByRole('combobox', { name: 'Mode', exact: true });
        await mode.tap();
        const dictionaries = page.getByRole('option', { name: 'Use dictionaries', exact: true });
        const fragments = await dictionaries.evaluate((element) => {
            const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
            while (walker.nextNode()) {
                const node = walker.currentNode;
                const offset = node.textContent?.indexOf('dictionaries') ?? -1;
                if (offset < 0) {
                    continue;
                }
                const range = document.createRange();
                range.setStart(node, offset);
                range.setEnd(node, offset + 'dictionaries'.length);
                return range.getClientRects().length;
            }
            return 0;
        });
        expect(fragments).toBe(1);
        await dictionaries.tap();
        await expect.poll(() => mode.innerText()).toBe('Use dictionaries');
        const layout = options.getByRole('combobox', { name: 'Text layout', exact: true });
        const label = await options.getByText('Text layout', { exact: true }).boundingBox();
        await page.touchscreen.tap(label!.x + 10, label!.y + label!.height / 2);
        await page.getByRole('option', { name: 'Single block', exact: true }).waitFor();
        expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
        await page.getByRole('listbox').waitFor({ state: 'hidden' });
        expect(await options.isVisible()).toBe(true);
        expect(await layout.innerText()).toBe('Auto');
        expect(await mode.innerText()).toBe('Use dictionaries');
        await options.getByRole('button', { name: 'Done', exact: true }).tap();
        expect(await dialog.locator('.recognition-toggle').textContent()).toContain('Use dictionaries');
        const footer = dialog.locator('.ocr-dialog-footer');
        const primary = footer.getByRole('button', { name: /^(Download & start OCR|Start OCR)$/ });
        const footerGeometry = await primary.evaluate((element) => {
            const box = element.getBoundingClientRect();
            return { left: box.left, right: box.right, top: box.top, bottom: box.bottom, width: innerWidth, height: innerHeight };
        });
        expect(footerGeometry.left).toBeGreaterThanOrEqual(0);
        expect(footerGeometry.right).toBeLessThanOrEqual(footerGeometry.width);
        expect(footerGeometry.top).toBeGreaterThanOrEqual(0);
        expect(footerGeometry.bottom).toBeLessThanOrEqual(footerGeometry.height);
        expect(await dialog.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1)).toBe(true);
    } finally {
        await context.close();
    }
});

it('keeps tablet chrome, pen ink and Back dismissals usable across folded viewport sizes', async () => {
    const context = await lifecycle.browser.newContext({
        viewport: { width: 900, height: 1100 },
        hasTouch: true,
        isMobile: true,
        reducedMotion: 'reduce',
    });
    const screenshotDir = await mkdtemp(join(tmpdir(), 'evb-folded-view-'));
    try {
        const page = await context.newPage();
        await setViewportSizeAndSettle(page, { width: 412, height: 820 });
        await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
        await page.getByRole('button', { name: 'Open File', exact: true }).first().waitFor();
        const start = page.locator('.start-shell:visible');
        await start.waitFor();
        await page.screenshot({ path: join(screenshotDir, 'folded-start.png') });
        expect(await start.count()).toBe(1);
        await expect.poll(() => page.getByRole('main').count()).toBe(1);
        expect((await page.getByRole('button', { name: 'Open File', exact: true }).first().boundingBox())!.height).toBeGreaterThanOrEqual(
            48,
        );
        const scanPages = page.getByRole('button', { name: 'Scan pages', exact: true });
        expect(await scanPages.isVisible()).toBe(true);
        expect((await scanPages.boundingBox())!.height).toBeGreaterThanOrEqual(48);
        const recentSearch = page.getByRole('searchbox', { name: 'Search recent files' });
        expect((await recentSearch.boundingBox())!.height).toBeGreaterThanOrEqual(48);
        expect((await page.getByRole('button', { name: 'Open File', exact: true }).first().boundingBox())!.y).toBeGreaterThanOrEqual(48);
        await setViewportSizeAndSettle(page, { width: 900, height: 1100 });
        expect((await page.getByRole('button', { name: 'Open File', exact: true }).first().boundingBox())!.height).toBeGreaterThanOrEqual(
            48,
        );
        const pdf = await PDFDocument.create();
        pdf.addPage([612, 792]).drawText('Tablet pen and Back fixture', { x: 60, y: 720 });
        pdf.addPage([612, 792]);
        await openPdfFromChooser(page, { name: 'pen.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
        await settleActiveOpen(page);
        const toolbar = page.locator('.editor-global-toolbar-shell');
        const tabs = page.locator('.tab-bar').first();
        const menu = page.getByRole('button', { name: 'Menu', exact: true });
        const back = () => page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })));
        const url = page.url();
        await tabs.waitFor();
        expect((await menu.boundingBox())?.height).toBeGreaterThanOrEqual(48);
        for (const width of [641, 768, 830, 1024, 1280, 900]) {
            await setViewportSizeAndSettle(page, { width, height: 1100 });
            await expect
                .poll(() => toolbar.evaluate((el) => el.scrollWidth - el.clientWidth), { message: 'toolbar overflow at ' + width })
                .toBe(0);
        }
        await setViewportSizeAndSettle(page, { width: 768, height: 1024 });
        await page.getByRole('button', { name: 'More tools' }).tap();
        await page.getByRole('menuitem', { name: 'Toggle Sidebar' }).tap();
        const selections = page.locator('.pdf-thumbnail-selection-toggle');
        await selections.nth(0).tap();
        await selections.nth(1).tap();
        const selectionBar = page.locator('.page-selection-bar');
        const count = selectionBar.locator('.page-selection-bar-label');
        await expect.poll(() => count.innerText()).toBe('2 pages selected');
        expect(await count.evaluate((el) => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight)).toBe(true);
        expect(await selectionBar.locator('button').count()).toBe(6);
        for (const button of await selectionBar.locator('button').all()) {
            const box = await button.boundingBox();
            expect(box!.width).toBeGreaterThanOrEqual(48);
            expect(box!.height).toBeGreaterThanOrEqual(48);
        }
        await selectionBar.getByRole('button', { name: 'Deselect All' }).tap();
        await selectionBar.waitFor({ state: 'hidden' });
        await selections.nth(0).tap();
        await expect.poll(() => count.innerText()).toBe('1 page selected');
        await selectionBar.getByRole('button', { name: 'Deselect All' }).tap();
        await selectionBar.waitFor({ state: 'hidden' });
        await page.getByRole('button', { name: 'More tools' }).tap();
        await page.getByRole('menuitem', { name: 'Toggle Sidebar' }).tap();
        await page.screenshot({ path: join(screenshotDir, 'tablet-reader.png') });
        await setViewportSizeAndSettle(page, { width: 390, height: 844 });
        await tabs.waitFor({ state: 'hidden' });
        await page.getByRole('button', { name: 'Jump to page' }).tap();
        const jump = page.getByRole('dialog', { name: 'Jump to page' });
        await jump.waitFor();
        for (const control of await jump.locator('input, button').all()) {
            const box = await control.boundingBox();
            expect(box).not.toBeNull();
            expect(box!.height).toBeGreaterThanOrEqual(48);
            expect(box!.x).toBeGreaterThanOrEqual(0);
            expect(box!.x + box!.width).toBeLessThanOrEqual(390);
        }
        expect(await back()).toBe(true);
        await jump.waitFor({ state: 'hidden' });
        await page.getByRole('button', { name: 'More tools' }).tap();
        await page.getByRole('menuitem', { name: 'Annotate' }).tap();
        const tools = page.getByRole('dialog', { name: 'Annotate' });
        await tools.getByRole('button', { name: 'Draw', exact: true }).tap();
        await tools.waitFor({ state: 'hidden' });
        const surface = page.locator('.page_container[data-page="1"] [data-placement-tool="draw"]');
        await surface.waitFor();
        const box = (await surface.boundingBox())!;
        const x = box.x + 65;
        const y = Math.max(110, box.y + 110);
        const cdp = await context.newCDPSession(page);
        const pen = (type: 'mousePressed' | 'mouseMoved' | 'mouseReleased', offset: number, force: number) =>
            cdp.send('Input.dispatchMouseEvent', {
                type,
                x: x + offset,
                y: y + offset / 2,
                force,
                pointerType: 'pen',
                button: 'left',
                buttons: type === 'mouseReleased' ? 0 : 1,
                clickCount: type === 'mouseMoved' ? 0 : 1,
            });
        await pen('mousePressed', 0, 0.9);
        await pen('mouseMoved', 20, 0.9);
        const rejected = await surface.evaluate((node) =>
            [true, false].map(
                (isPrimary) =>
                    !node.dispatchEvent(
                        new PointerEvent('pointerdown', {
                            pointerId: isPrimary ? 90 : 91,
                            isPrimary,
                            pointerType: 'touch',
                            bubbles: true,
                            cancelable: true,
                        }),
                    ),
            ),
        );
        expect(rejected).toEqual([true, true]);
        expect(
            await surface.evaluate((node) => node.dispatchEvent(new TouchEvent('touchstart', { bubbles: true, cancelable: true }))),
        ).toBe(false);
        await pen('mouseMoved', 70, 0.9);
        await pen('mouseReleased', 90, 0);
        const undo = page.locator('#compact-bottom-modebar-host').getByRole('button', { name: 'Undo', exact: true });
        await expect.poll(() => undo.isEnabled()).toBe(true);
        const strokes = page.locator('.pdf-annotation-editor-shape [data-annotation-visual] polyline');
        await strokes.first().waitFor();
        const heavy = await strokes.first().evaluate((el) => parseFloat(getComputedStyle(el).strokeWidth));
        await pen('mousePressed', 110, 0.2);
        await pen('mouseMoved', 135, 0.2);
        await pen('mouseReleased', 160, 0);
        await expect.poll(() => strokes.count()).toBe(2);
        expect(await strokes.last().evaluate((el) => parseFloat(getComputedStyle(el).strokeWidth))).toBeLessThan(heavy);
        await page.screenshot({ path: join(screenshotDir, 'folded-pen.png') });
        await page.getByRole('button', { name: 'Style', exact: true }).tap();
        const style = page.getByRole('dialog', { name: 'Style' });
        await style.waitFor();
        expect(await back()).toBe(true);
        await style.waitFor({ state: 'hidden' });
        expect(await surface.isVisible()).toBe(true);
        expect(await back()).toBe(true);
        await surface.waitFor({ state: 'hidden' });
        expect(await back()).toBe(false);
        expect(page.url()).toBe(url);
        await setViewportSizeAndSettle(page, { width: 1100, height: 780 });
        await tabs.waitFor();
        expect(await strokes.count()).toBe(2);
    } finally {
        await context.close();
        await rm(screenshotDir, { recursive: true, force: true });
    }
});

it.each([
    {
        locale: 'en-US',
        language: 'en',
        openLabel: 'Open File',
        moreTools: 'More tools',
        dialogName: 'Recognize text',
        close: 'Close',
        mode: 'Mode',
        search: 'Search by language or code',
        clear: 'Clear search',
    },
    {
        locale: 'de-DE',
        language: 'de',
        openLabel: 'Datei öffnen',
        moreTools: 'Weitere Werkzeuge',
        dialogName: 'Text erkennen',
        close: 'Schließen',
        mode: 'Modus',
        search: 'Nach Name oder Code suchen',
        clear: 'Suche löschen',
    },
    {
        locale: 'ru-RU',
        language: 'ru',
        openLabel: 'Открыть файл',
        moreTools: 'Ещё',
        dialogName: 'Распознать текст',
        close: 'Закрыть',
        mode: 'Режим',
        search: 'Поиск по названию или коду',
        clear: 'Очистить поиск',
    },
] as const)(
    'keeps large mobile OCR controls readable in $locale',
    async ({ locale, language, openLabel, moreTools, dialogName, close, mode, search, clear }) => {
        const context = await lifecycle.browser.newContext({
            viewport: { width: 320, height: 720 },
            hasTouch: true,
            isMobile: true,
            locale,
            reducedMotion: 'reduce',
        });
        try {
            await context.addInitScript(
                ({ site, lang }) => {
                    if (window === window.top && location.origin === site && localStorage.getItem('evb-viewer:browser:settings') === null) {
                        localStorage.setItem(
                            'evb-viewer:browser:settings',
                            JSON.stringify({
                                version: 2,
                                authorName: 'User',
                                theme: 'light',
                                locale: lang,
                                defaultZoomPreset: 'fit-width',
                                defaultViewMode: 'single',
                                defaultContinuousScroll: true,
                                defaultAnnotationColor: '#ffd400',
                                uiScale: 'large',
                            }),
                        );
                    }
                },
                { site: lifecycle.origin, lang: language },
            );
            const page = await context.newPage();
            const pdf = await PDFDocument.create();
            pdf.addPage([612, 792]);
            await openPdfFromChooser(
                page,
                { name: 'mobile-ocr-large.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) },
                lifecycle.origin,
                openLabel,
            );
            await settleActiveOpen(page);
            expect(await page.locator('html').getAttribute('lang')).toMatch(new RegExp(`^${language}`, 'u'));
            expect(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize)).toBe('20px');
            await page.getByRole('button', { name: moreTools, exact: true }).tap();
            await page.getByRole('menuitem', { name: /\(OCR\)…$/u }).tap();
            const dialog = page.getByRole('dialog', { name: dialogName });
            const closeButton = dialog.getByRole('button', { name: close, exact: true });
            expect((await closeButton.boundingBox())!.height).toBeGreaterThanOrEqual(48);
            await expectTouchButtonRows(dialog.locator('.ocr-dialog-footer button'), 2);
            await dialog.locator('.recognition-toggle').tap();
            const options = page.locator('.ocr-dialog-content');
            const modeSelect = options.getByRole('combobox', { name: mode, exact: true });
            expect((await modeSelect.boundingBox())!.height).toBeGreaterThanOrEqual(48);
            expect((await modeSelect.boundingBox())!.width).toBeGreaterThanOrEqual(48);
            expect(
                await modeSelect.evaluate((el) => Boolean(document.getElementById(el.getAttribute('aria-describedby')!)?.textContent)),
            ).toBe(true);
            await modeSelect.tap();
            await page.getByRole('option').first().waitFor();
            expect(await page.getByRole('option').count()).toBe(3);
            await page.keyboard.press('Escape');
            await expect.poll(() => modeSelect.evaluate((element) => element === document.activeElement)).toBe(true);
            await page.keyboard.press('Escape');
            await expect
                .poll(() => dialog.locator('.recognition-toggle').evaluate((element) => element === document.activeElement))
                .toBe(true);
            await dialog.locator('.language-summary').tap();
            const languagePage = page.locator('.ocr-dialog-content');
            const searchInput = languagePage.getByRole('textbox', { name: search, exact: true });
            expect((await searchInput.boundingBox())!.height).toBeGreaterThanOrEqual(48);
            await searchInput.fill('German');
            const clearButton = languagePage.getByRole('button', { name: clear, exact: true });
            expect((await clearButton.boundingBox())!.height).toBeGreaterThanOrEqual(48);
            expect((await clearButton.boundingBox())!.width).toBeGreaterThanOrEqual(48);
            await clearButton.tap();
            expect(await searchInput.inputValue()).toBe('');
            await languagePage.locator('[data-language-code="deu"] .language-choice').tap();
            const german = languagePage.locator('.language-selected[data-language-code="deu"]');
            const geometry = await german.evaluate((row) => {
                const word = row.querySelector('.language-name')!;
                const range = document.createRange();
                range.selectNodeContents(word);
                const wordBox = range.getBoundingClientRect();
                const promoteBox = row.querySelector('.language-promote')!.getBoundingClientRect();
                const removeBox = row.querySelector('.language-remove')!.getBoundingClientRect();
                return {
                    lines: range.getClientRects().length,
                    nameRight: wordBox.right,
                    promoteLeft: promoteBox.left,
                    promoteRight: promoteBox.right,
                    removeLeft: removeBox.left,
                    fits: row.scrollWidth <= row.clientWidth + 1,
                };
            });
            expect(geometry.lines).toBe(1);
            expect(geometry.fits).toBe(true);
            expect(geometry.promoteLeft).toBeGreaterThanOrEqual(geometry.nameRight - 1);
            expect(geometry.removeLeft).toBeGreaterThanOrEqual(geometry.promoteRight - 1);
            await expectTouchButtonRows(german.locator('button'), 2);
            expect(await languagePage.locator('.language-selection-count').isVisible()).toBe(true);
            await page.keyboard.press('Escape');
            await dialog.waitFor();
            const combobox = dialog.getByRole('combobox').first();
            expect((await combobox.boundingBox())!.height).toBeGreaterThanOrEqual(48);
            await combobox.tap();
            const pageLabels = page.getByRole('option');
            await pageLabels.first().waitFor();
            expect(await pageLabels.count()).toBe(3);
            const labelGeometry = await pageLabels.evaluateAll((labels) =>
                labels.map((label) => {
                    const rect = label.getBoundingClientRect();
                    const text = label.querySelector('.app-select-content__item-label')!;
                    return {
                        left: rect.left,
                        right: rect.right,
                        viewport: window.innerWidth,
                        fits: text.scrollWidth <= text.clientWidth + 1,
                    };
                }),
            );
            for (const label of labelGeometry) {
                expect(label.left).toBeGreaterThanOrEqual(0);
                expect(label.right).toBeLessThanOrEqual(label.viewport);
                expect(label.fits).toBe(true);
            }
        } finally {
            await context.close();
        }
    },
);

it(
    'keeps compact jump-to-page pinned across soft-keyboard height resize and reuses the warm engine worker',
    { timeout: 60_000 },
    async () => {
        const context = await lifecycle.browser.newContext({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
        try {
            const page = await context.newPage();
            await page.addInitScript(() => {
                const state = { engineWorkerSpawns: 0 };
                Reflect.set(window, '__engineWorkerStats', state);
                const NativeWorker = window.Worker;
                window.Worker = new Proxy(NativeWorker, {
                    construct(Target, args) {
                        const workerUrl = String(args[0]);
                        const workerName = typeof args[1] === 'object' && args[1] !== null ? Reflect.get(args[1], 'name') : undefined;
                        if (workerUrl.includes('engine.worker') || workerName === 'Document engine') {
                            state.engineWorkerSpawns += 1;
                        }
                        return Reflect.construct(Target, args);
                    },
                });
            });
            const pdf = await PDFDocument.create();
            for (let i = 1; i <= 20; i += 1) {
                pdf.addPage([612, 792]).drawText(`Compact keyboard jump fixture page ${i}`, { x: 48, y: 720, size: 18 });
            }
            await openPdfFromChooser(
                page,
                {
                    name: 'compact-keyboard-jump.pdf',
                    mimeType: 'application/pdf',
                    buffer: Buffer.from(await pdf.save()),
                },
                lifecycle.origin,
            );
            await settleActiveOpen(page);

            const chip = page.getByRole('button', { name: 'Jump to page' });
            const reader = page.locator('[data-document-viewer-chassis-viewport]').first();
            const spawnsBeforeJump = await page.evaluate(
                () => (Reflect.get(window, '__engineWorkerStats') as { engineWorkerSpawns: number }).engineWorkerSpawns,
            );

            await chip.click();
            const jumpDialog = page.getByRole('dialog', { name: 'Jump to page' });
            const pageInput = jumpDialog.getByRole('textbox', { name: 'Jump to page' });
            await pageInput.fill('15');
            // Simulate Android adjustResize soft keyboard shrinking the viewport while the dialog is open.
            await page.setViewportSize({ width: 390, height: 500 });
            await expect.poll(() => reader.evaluate((el) => el.clientHeight)).toBeLessThan(550);

            // Submit jump while viewport height is compressed, then restore full height as keyboard dismisses.
            await jumpDialog.getByRole('button', { name: 'Jump to page' }).click();
            await page.setViewportSize({ width: 390, height: 844 });

            await expect.poll(() => chip.textContent()).toContain('15 / 20');
            await expect
                .poll(
                    () =>
                        page
                            .locator('.page_container[data-page="15"] canvas')
                            .evaluateAll((canvases) => canvases.some((canvas) => (canvas as HTMLCanvasElement).width > 0)),
                    { timeout: 15_000 },
                )
                .toBe(true);

            // Sample settled placement right below the compact topbar, then confirm no delayed shift follows.
            const measurePlacement = () =>
                reader.evaluate((viewport) => {
                    const topInset = Number.parseFloat(getComputedStyle(viewport).scrollPaddingBlockStart) || 0;
                    const page14 = viewport.querySelector<HTMLElement>('.page_container[data-page="14"]');
                    const page15 = viewport.querySelector<HTMLElement>('.page_container[data-page="15"]');
                    const viewportRect = viewport.getBoundingClientRect();
                    return {
                        clientHeight: viewport.clientHeight,
                        scrollTop: viewport.scrollTop,
                        topInset,
                        page14Bottom: page14 ? page14.getBoundingClientRect().bottom - viewportRect.top : null,
                        page15Top: page15 ? page15.getBoundingClientRect().top - viewportRect.top : null,
                    };
                });

            await expect.poll(async () => (await measurePlacement()).clientHeight).toBeGreaterThan(750);
            const afterRender = await measurePlacement();
            await page.waitForTimeout(450);
            const settled = await measurePlacement();

            expect(afterRender.topInset).toBeGreaterThan(0);
            expect(settled.page15Top).not.toBeNull();
            // No delayed upward snap after pages paint.
            expect(Math.abs(settled.scrollTop - afterRender.scrollTop)).toBeLessThanOrEqual(1);
            expect(Math.abs((settled.page15Top ?? 0) - (afterRender.page15Top ?? 0))).toBeLessThanOrEqual(1);
            // Page 15 sits cleanly below the topbar inset (not pushed down by a scaled viewportYFraction),
            // and page 14 stays tucked above the topbar bottom rather than sticking out below it.
            expect(settled.page15Top!).toBeGreaterThanOrEqual(settled.topInset);
            expect(settled.page15Top!).toBeLessThanOrEqual(settled.topInset + 32);
            if (settled.page14Bottom !== null) {
                expect(settled.page14Bottom).toBeLessThanOrEqual(settled.topInset + 1);
            }

            const spawnsAfterJump = await page.evaluate(
                () => (Reflect.get(window, '__engineWorkerStats') as { engineWorkerSpawns: number }).engineWorkerSpawns,
            );
            // Jumping across cold pages reuses the warm engine worker instead of spawning per page/read.
            expect(spawnsAfterJump - spawnsBeforeJump).toBe(0);
        } finally {
            await context.close();
        }
    },
);

it('navigates case-sensitive lowercase vs uppercase Roman, offset, and prefixed page labels without clipping or width jitter', async () => {
    const buildLabelPdf = async (
        pageCount: number,
        ranges: Array<{ start: number; style: 'D' | 'R' | 'r'; prefix?: string; first: number }>,
    ) => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
            pdf.addPage([612, 792]).drawText(`Page ${String(pageNumber)} sample text`, { x: 48, y: 720, font, size: 18 });
        }
        const nums = ranges.flatMap((range) => [
            range.start,
            pdf.context.obj({
                S: PDFName.of(range.style),
                ...(range.prefix ? { P: PDFString.of(range.prefix) } : {}),
                St: PDFNumber.of(range.first),
            }),
        ]);
        pdf.catalog.set(PDFName.of('PageLabels'), pdf.context.register(pdf.context.obj({ Nums: nums })));
        return Buffer.from(await pdf.save());
    };

    const readFieldGeometry = (page: Awaited<ReturnType<typeof lifecycle.browser.newPage>>) =>
        page.evaluate(() => {
            const display = document.querySelector<HTMLElement>('#editor-global-toolbar-host .page-controls-display');
            if (!display) {
                throw new Error('Missing .page-controls-display in active toolbar');
            }
            const displayRect = display.getBoundingClientRect();
            const primary = display.querySelector<HTMLElement>('.page-controls-current-primary');
            const secondary = display.querySelector<HTMLElement>('.page-controls-current-secondary');
            const current = display.querySelector<HTMLElement>('.page-controls-current');
            const total = display.querySelector<HTMLElement>('.page-controls-total');
            const clippedParts: string[] = [];
            for (const [name, element] of [
                ['display', display],
                ['current', current],
                ['primary', primary],
                ['secondary', secondary],
                ['total', total],
            ] as const) {
                if (!element) {
                    continue;
                }
                const rect = element.getBoundingClientRect();
                const style = getComputedStyle(element);
                if (element.scrollWidth > element.clientWidth + 1) {
                    clippedParts.push(`${name}:scroll(${element.scrollWidth}>${element.clientWidth})`);
                }
                if (name !== 'display' && (rect.left < displayRect.left - 1 || rect.right > displayRect.right + 1)) {
                    clippedParts.push(`${name}:bounds`);
                }
                if (style.textOverflow === 'ellipsis' && style.overflowX === 'hidden') {
                    clippedParts.push(`${name}:ellipsis`);
                }
            }
            return {
                displayWidth: displayRect.width,
                primaryText: primary?.textContent?.trim() ?? '',
                secondaryText: secondary?.textContent?.trim() ?? '',
                totalText: total?.textContent?.trim() ?? '',
                clippedParts,
            };
        });

    const enterLabel = async (page: Awaited<ReturnType<typeof lifecycle.browser.newPage>>, value: string) => {
        await page.locator('#editor-global-toolbar-host .page-controls-display:not([disabled])').click();
        const input = page.locator('#editor-global-toolbar-host .page-controls-inline-input');
        await input.waitFor({ state: 'visible' });
        await input.fill(value);
        await input.press('Enter');
    };

    const caseSensitivePdf = await buildLabelPdf(20, [
        { start: 0, style: 'R', first: 1 },
        { start: 10, style: 'r', first: 1 },
    ]);
    const prefixedPdf = await buildLabelPdf(20, [{ start: 0, style: 'D', prefix: 'Appendix-', first: 100 }]);

    const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 800 } });
    const page = await context.newPage();
    const problems = collectConsoleProblems(page);
    try {
        await openPdfFromChooser(page, { name: 'page-label-case.pdf', mimeType: 'application/pdf', buffer: caseSensitivePdf });
        await settleActiveOpen(page);
        // Page 4 is uppercase "IV"; page 14 is lowercase "iv". Typing "iv" must land on page 14.
        await enterLabel(page, 'iv');
        await expect.poll(async () => (await readFieldGeometry(page)).primaryText).toBe('iv');
        const romanMetrics = await readFieldGeometry(page);
        expect(romanMetrics.secondaryText).toBe('(14)');
        expect(romanMetrics.totalText).toBe('20');
        expect(romanMetrics.clippedParts).toEqual([]);
        await expect.poll(() => page.locator('.page_container[data-page="14"] .text-layer').innerText()).toContain('Page 14 sample text');

        await enterLabel(page, 'IV');
        await expect.poll(async () => (await readFieldGeometry(page)).primaryText).toBe('IV');
        const upperMetrics = await readFieldGeometry(page);
        expect(upperMetrics.secondaryText).toBe('(4)');
        expect(Math.abs(upperMetrics.displayWidth - romanMetrics.displayWidth)).toBeLessThanOrEqual(1);

        await page.locator('#editor-global-toolbar-host .page-controls-display:not([disabled])').click();
        await page.locator('#editor-global-toolbar-host .page-controls-inline-input').waitFor({ state: 'visible' });
        const editingWidth = await page
            .locator('#editor-global-toolbar-host .page-controls-display.is-editing')
            .evaluate((node) => node.getBoundingClientRect().width);
        expect(Math.abs(editingWidth - upperMetrics.displayWidth)).toBeLessThanOrEqual(1);
        await page.keyboard.press('Escape');

        const prefixedPage = await context.newPage();
        try {
            await openPdfFromChooser(prefixedPage, { name: 'page-label-prefixed.pdf', mimeType: 'application/pdf', buffer: prefixedPdf });
            await settleActiveOpen(prefixedPage);
            await enterLabel(prefixedPage, 'Appendix-119');
            await expect.poll(async () => (await readFieldGeometry(prefixedPage)).primaryText).toBe('Appendix-119');
            const prefixedMetrics = await readFieldGeometry(prefixedPage);
            expect(prefixedMetrics.secondaryText).toBe('(20)');
            expect(prefixedMetrics.totalText).toBe('20');
            expect(prefixedMetrics.clippedParts).toEqual([]);
            await expect
                .poll(() => prefixedPage.locator('.page_container[data-page="20"] .text-layer').innerText())
                .toContain('Page 20 sample text');
        } finally {
            await prefixedPage.close();
        }
        expect(problems).toEqual([]);
    } finally {
        await context.close();
    }
});
