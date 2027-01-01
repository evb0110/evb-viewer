import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, PDFArray, PDFName, PDFString, PDFHexString, rgb } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import { LOCALE_MESSAGES } from '@i18n-app';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    openPdfFromChooser,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';
import { createReadingBook } from './documentReadingTestHelpers';

describe('browser document lifecycle UI', () => {
    it('keeps compact print full screen and dismisses it with Android Back', async () => {
        const context = await lifecycle.browser.newContext({
            viewport: { width: 360, height: 786 },
            hasTouch: true,
            isMobile: true,
            reducedMotion: 'reduce',
        });
        try {
            const page = await context.newPage();
            await openPdfFromChooser(page, 'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf');
            await settleActiveOpen(page);
            // On a phone document commands live in More tools; the app menu keeps app-level items.
            await page.getByRole('button', { name: 'More tools', exact: true }).tap();
            await page.getByRole('menuitem', { name: 'File', exact: true }).tap();
            await page.getByRole('menuitem', { name: 'Print', exact: true }).tap();
            const dialog = page.getByRole('dialog', { name: 'Print', exact: true });
            await dialog.waitFor();
            const box = await dialog.boundingBox();
            expect(box).not.toBeNull();
            expect(Math.abs(box!.x)).toBeLessThanOrEqual(1);
            expect(Math.abs(box!.y)).toBeLessThanOrEqual(1);
            expect(Math.abs(box!.width - 360)).toBeLessThanOrEqual(1);
            expect(Math.abs(box!.height - 786)).toBeLessThanOrEqual(1);
            expect(await dialog.getByRole('radiogroup', { name: 'Pages', exact: true }).count()).toBe(1);
            const scopeItems = dialog.getByRole('radiogroup', { name: 'Pages', exact: true }).locator('[data-slot="item"]');
            expect(await scopeItems.count()).toBeGreaterThan(0);
            for (let index = 0; index < (await scopeItems.count()); index += 1) {
                const item = scopeItems.nth(index);
                const bounds = await item.boundingBox();
                expect(bounds!.height).toBeGreaterThanOrEqual(48);
            }
            for (const label of ['Single pages', 'Facing pages', 'Auto', 'Portrait', 'Landscape']) {
                const button = dialog.getByRole('button', { name: label, exact: true });
                expect((await button.boundingBox())!.height).toBeGreaterThanOrEqual(48);
            }

            expect(await dialog.getByRole('button', { name: 'Cancel', exact: true }).count()).toBe(0);
            for (const button of [
                dialog.getByRole('button', { name: 'Print…', exact: true }),
                dialog.getByRole('button', { name: 'Close', exact: true }),
            ]) {
                const bounds = await button.boundingBox();
                expect(bounds!.width).toBeGreaterThanOrEqual(48);
                expect(bounds!.height).toBeGreaterThanOrEqual(48);
            }
            const scrollOwners = await dialog.evaluate(
                (root) =>
                    [...root.querySelectorAll('*')].filter((node) => {
                        const style = getComputedStyle(node);
                        return /(auto|scroll)/u.test(style.overflowY) && node.scrollHeight > node.clientHeight + 1 && node.clientHeight > 0;
                    }).length,
            );
            expect(scrollOwners).toBeLessThanOrEqual(1);
            expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
            await dialog.waitFor({ state: 'hidden' });
        } finally {
            await context.close();
        }
    });

    it('leaves Undo pressed in the print dialog to the dialog', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 800 } });
        try {
            await openPdfFromChooser(page, await createReadingBook('Book', 'undo-behind-dialog.pdf'));
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await page.getByRole('tab', { name: 'Pages', exact: true }).click();
            await page.getByRole('gridcell', { name: 'Page 3', exact: true }).click({ button: 'right' });
            await page.getByRole('menuitem', { name: 'Set as Opening Page', exact: true }).click();
            const undo = page.getByRole('button', { name: 'Undo', exact: true });
            await expect.poll(() => undo.isEnabled()).toBe(true);
            await page.keyboard.press('ControlOrMeta+P');
            const dialog = page.getByRole('dialog', { name: 'Print', exact: true });
            await dialog.waitFor();
            await page.keyboard.press('ControlOrMeta+Z');
            await page.keyboard.press('Escape');
            await dialog.waitFor({ state: 'hidden' });
            expect(await undo.isEnabled()).toBe(true);
            await page.keyboard.press('ControlOrMeta+Z');
            await expect.poll(() => undo.isEnabled()).toBe(false);
        } finally {
            await page.close();
        }
    });

    it('paints the selected and unselected print scope in forced colors', async () => {
        const page = await lifecycle.browser.newPage({ forcedColors: 'active', viewport: { width: 1280, height: 800 } });
        try {
            await openPdfFromChooser(page, 'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf');
            await page.getByRole('button', { name: 'Print', exact: true }).click();
            const dialog = page.getByRole('dialog', { name: 'Print', exact: true });
            const all = dialog.getByRole('radio', { name: /^All pages/u });
            const current = dialog.getByRole('radio', { name: /^Current page/u });
            await current.click();
            await page.mouse.move(0, 0);
            expect(await current.isChecked()).toBe(true);
            // A shadow-only ring and a background-only dot both disappear in
            // forced colors, even when the accessibility tree is correct.
            const sample = async (radio: typeof current) => {
                const { data, width, height, channels } = decode(await radio.screenshot({ scale: 'css', animations: 'disabled' }));
                const row = Math.floor(height / 2) * width;
                const pixel = (x: number) => Array.from(data.slice((row + x) * channels, (row + x + 1) * channels));
                return { center: pixel(Math.floor(width / 2)), diameter: Array.from({ length: width }, (_, i) => pixel(i)) };
            };
            const empty = await sample(all);
            const selected = await sample(current);
            expect(empty.diameter.some((pixel) => pixel.some((v, i) => v !== empty.center[i]))).toBe(true);
            expect(selected.center).not.toEqual(empty.center);
        } finally {
            await page.close();
        }
    });

    it('keeps print dialog option labels stationary without font-weight switching when selection changes', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 800 } });
        try {
            await openPdfFromChooser(page, 'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf');
            await settleActiveOpen(page);
            await page.getByRole('button', { name: 'Print', exact: true }).click();
            const dialog = page.getByRole('dialog', { name: 'Print', exact: true });
            await dialog.waitFor();
            await dialog.evaluate((root) =>
                Promise.all(root.getAnimations({ subtree: true }).map((animation) => animation.finished.catch(() => undefined))),
            );

            const measure = () =>
                dialog.evaluate((root) => {
                    const labels = [...root.querySelectorAll<HTMLElement>('.print-option, .app-radio-group__label')];
                    return labels.map((node) => {
                        const range = document.createRange();
                        range.selectNodeContents(node);
                        const { left, width } = range.getBoundingClientRect();
                        return {
                            text: node.textContent?.trim() ?? '',
                            left,
                            width,
                            fontWeight: getComputedStyle(node).fontWeight,
                        };
                    });
                });

            const initial = await measure();
            expect(initial.length).toBeGreaterThanOrEqual(8);

            for (const label of ['Facing pages', 'Facing with first page single', 'Single pages', 'Portrait', 'Landscape', 'Auto']) {
                const button = dialog.getByRole('button', { name: label, exact: true });
                await button.click();
                await expect.poll(() => button.getAttribute('aria-pressed')).toBe('true');
                expect(await measure()).toEqual(initial);
            }

            const currentPageRadio = dialog.getByRole('radio', { name: /^Current page/u });
            await currentPageRadio.click();
            expect(await currentPageRadio.isChecked()).toBe(true);
            expect(await measure()).toEqual(initial);
        } finally {
            await page.close();
        }
    });

    it('paints both sides of a print transfer boundary on a poster at its original size', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 800 } });
        const problems = collectConsoleProblems(page);
        try {
            await page.addInitScript(() => {
                window.print = () => {
                    const sheet = document.querySelector<HTMLImageElement>('.browser-print-page img')!;
                    const canvas = document.createElement('canvas');
                    canvas.width = 1;
                    canvas.height = sheet.naturalHeight;
                    const context = canvas.getContext('2d')!;
                    context.drawImage(sheet, 0, 0, 1, canvas.height);
                    const column = context.getImageData(0, 0, 1, canvas.height).data;
                    const sample = (y: number) => Array.from(column.slice(4 * y, 4 * y + 4));
                    Reflect.set(window.top!, '__poster', {
                        size: [sheet.naturalWidth, sheet.naturalHeight],
                        colors: [0, 4091, 4092, 4500, 4599].map(sample),
                    });
                };
            });
            // 4,100 x 4,600 pixels at 300 DPI. The red band crosses the
            // 16 MP transfer boundary and the blue band is in the final strip.
            const pdf = await PDFDocument.create();
            const poster = pdf.addPage([984, 1104]);
            poster.drawRectangle({ x: 0, y: 0, width: 984, height: 1104, color: rgb(1, 0, 0) });
            poster.drawRectangle({ x: 0, y: 0, width: 984, height: 48, color: rgb(0, 0, 1) });
            await openPdfFromChooser(page, { name: 'poster.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
            await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });
            await page.getByRole('button', { name: 'File', exact: true }).click();
            await page.getByRole('menuitem', { name: /^Print Current Page/u }).click();
            const red = [255, 0, 0, 255];
            const blue = [0, 0, 255, 255];
            await expect
                .poll(() => page.evaluate(() => Reflect.get(window, '__poster')), { timeout: 20_000 })
                .toEqual({
                    size: [4100, 4600],
                    colors: [red, red, red, blue, blue],
                });
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });

    // T3/C2, issue #1037: foreign FreeText is printable when its viewer supplies
    // the appearance. Explicit /AP remains authoritative (ADR 0003).
    it('prints existing FreeText without AP and preserves explicit appearances', async () => {
        const evidence = resolve(process.cwd(), `.devkit/1037/browser-${process.pid}`);
        mkdirSync(evidence, { recursive: true });
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_280,
                height: 800,
            },
        });
        const problems = collectConsoleProblems(page);
        let printStartedAt: number | undefined;
        try {
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                window.print = () => {
                    const image = document.querySelector<HTMLImageElement>('.browser-print-page img');
                    if (!image) {
                        throw new Error('No printed page');
                    }
                    const canvas = document.createElement('canvas');
                    canvas.width = image.naturalWidth;
                    canvas.height = image.naturalHeight;
                    canvas.getContext('2d')!.drawImage(image, 0, 0);
                    const pixels = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height).data;
                    const red: number[][] = [];
                    const cyan: number[][] = [];
                    for (let index = 0; index < pixels.length; index += 4) {
                        const point = [((index / 4) % canvas.width) / canvas.width, Math.floor(index / 4 / canvas.width) / canvas.height];
                        if (pixels[index]! > 150 && pixels[index + 1]! < 100 && pixels[index + 2]! < 100) {
                            red.push(point);
                        }
                        if (pixels[index]! < 100 && pixels[index + 1]! > 150 && pixels[index + 2]! > 150) {
                            cyan.push(point);
                        }
                    }
                    Reflect.set(window.top!, '__freeTextPrint', {
                        red,
                        cyan,
                        image: canvas.toDataURL(),
                    });
                };
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const pdf = await PDFDocument.load(readFileSync(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf')));
            const first = pdf.getPage(0);
            const annotations = first.node.lookup(PDFName.of('Annots'), PDFArray);
            annotations.push(
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'FreeText',
                        F: 4,
                        Rect: [72, 550, 350, 630],
                        Contents: PDFHexString.fromText('Foreign FreeText\nПривет мир'),
                        DA: PDFString.of('/Helvetica 18 Tf 1 0 0 rg'),
                    }),
                ),
            );
            const appearance = pdf.context.register(
                pdf.context.flateStream('0 1 1 rg 0 0 80 80 re f', {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 80, 80],
                    Resources: {},
                }),
            );
            annotations.push(
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'FreeText',
                        F: 4,
                        Rect: [400, 550, 480, 630],
                        Contents: PDFString.of('Explicit AP overrides this red text'),
                        DA: PDFString.of('/Helvetica 18 Tf 1 0 0 rg'),
                        AP: { N: appearance },
                    }),
                ),
            );
            const input = Buffer.from(await pdf.save());
            writeFileSync(resolve(evidence, 'input.pdf'), input);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (
                await chooser
            ).setFiles({
                name: 'foreign-freetext-print.pdf',
                mimeType: 'application/pdf',
                buffer: input,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });
            await page.screenshot({ path: resolve(evidence, 'opened.png') });
            printStartedAt = Date.now();
            await page
                .getByRole('button', {
                    name: 'Print',
                    exact: true,
                })
                .click();
            // Measure the mounted dialog, including its modal gutter, font and
            // button slots, for every shipped translation and an unbroken word.
            for (const [locale, messages] of Object.entries(LOCALE_MESSAGES)) {
                await page.evaluate(async (locale) => {
                    const app = Reflect.get(document.querySelector('#__nuxt')!, '__vue_app__');
                    await app.$nuxt.$localeRuntime.setLocale(locale);
                    await document.fonts.ready;
                }, locale);
                const labels = [
                    messages.print.layoutSingle,
                    messages.print.layoutFacing,
                    messages.print.layoutFacingFirstSingle,
                    messages.settings.uiScaleAuto,
                    messages.print.orientationPortrait,
                    messages.print.orientationLandscape,
                ];
                const options = page.getByRole('dialog').locator('button[aria-pressed]');
                await expect.poll(() => options.allTextContents().then((labels) => labels.map((label) => label.trim()))).toEqual(labels);
                const measure = () =>
                    options.evaluateAll((buttons) => {
                        const rects = buttons.map((button) => button.getBoundingClientRect());
                        const grid = buttons[0]!.parentElement!.parentElement!.parentElement!;
                        const gridRect = grid.getBoundingClientRect();
                        return {
                            wrapped: buttons
                                .filter((button) => {
                                    const range = document.createRange();
                                    range.selectNodeContents(button);
                                    return new Set([...range.getClientRects()].map((rect) => Math.round(rect.top))).size > 1;
                                })
                                .map((button) => button.textContent?.trim()),
                            clipped: buttons
                                .filter((button) =>
                                    [button, ...button.querySelectorAll('*')].some(
                                        (element) => element.clientWidth > 0 && element.scrollWidth > element.clientWidth + 1,
                                    ),
                                )
                                .map((button) => button.textContent?.trim()),
                            overlap: Math.max(...rects.slice(0, 3).map((rect) => rect.right)) - rects[3]!.left,
                            escapes: Math.max(0, ...rects.map((rect) => rect.right - gridRect.right)),
                            aligns: buttons.map((button) => getComputedStyle(button).textAlign),
                            heights: rects.map((rect) => rect.height),
                            layoutWidth: buttons[0]!.parentElement!.getBoundingClientRect().width,
                            gridWidth: gridRect.width,
                        };
                    });
                const geometry = await measure();
                expect(geometry.wrapped, locale).toEqual([]);
                expect(geometry.clipped, locale).toEqual([]);
                expect(geometry.overlap, locale).toBeLessThan(0);
                expect(geometry.escapes, locale).toBe(0);
                expect(new Set(geometry.aligns), locale).toEqual(new Set(['start']));
                expect(
                    geometry.heights.every((height) => height > 0),
                    locale,
                ).toBe(true);
                expect(geometry.layoutWidth, locale).toBeGreaterThan(geometry.gridWidth / 2);
                if (locale === 'de') {
                    const compound = 'Doppelseitenmitersterseiteeinzelndargestelltundnummeriert';
                    await page.evaluate(
                        ({ locale, messages, compound }) => {
                            const app = Reflect.get(document.querySelector('#__nuxt')!, '__vue_app__');
                            app.$nuxt.$localeRuntime.setLocaleMessage(locale, {
                                ...messages,
                                print: { ...messages.print, layoutFacingFirstSingle: compound },
                            });
                        },
                        { locale, messages, compound },
                    );
                    await expect
                        .poll(() =>
                            options
                                .nth(2)
                                .textContent()
                                .then((text) => text?.trim()),
                        )
                        .toBe(compound);
                    const fallback = await measure();
                    expect(fallback.wrapped).toEqual([compound]);
                    expect(fallback.clipped).toEqual([]);
                    expect(fallback.overlap).toBeLessThan(0);
                    expect(fallback.escapes).toBe(0);
                }
            }
            await page.evaluate(async () => {
                const app = Reflect.get(document.querySelector('#__nuxt')!, '__vue_app__');
                await app.$nuxt.$localeRuntime.setLocale('en');
            });
            await page
                .getByRole('button', {
                    name: 'Print…',
                    exact: true,
                })
                .click();
            await expect.poll(() => page.evaluate(() => Boolean(Reflect.get(window, '__freeTextPrint'))), { timeout: 15_000 }).toBe(true);
            const output = await page.evaluate(
                () =>
                    Reflect.get(window, '__freeTextPrint') as {
                        red: number[][];
                        cyan: number[][];
                        image: string;
                    },
            );
            writeFileSync(resolve(evidence, 'printed.png'), Buffer.from(output.image.split(',')[1]!, 'base64'));
            writeFileSync(
                resolve(evidence, 'result.json'),
                JSON.stringify({
                    elapsedMs: Date.now() - printStartedAt,
                    red: output.red.length,
                    cyan: output.cyan.length,
                    problems,
                }),
            );
            expect(output.red.length).toBeGreaterThan(200);
            expect(output.cyan.length).toBeGreaterThan(1_000);
            // Both appearances keep their source rectangles, and the explicit AP never becomes text.
            expect(output.red.every(([x, y]) => x! >= 72 / 612 && x! < 350 / 612 && y! > 0.2 && y! < 0.34)).toBe(true);
            expect(output.cyan.every(([x, y]) => x! > 0.65 && x! < 0.79 && y! > 0.2 && y! < 0.34)).toBe(true);
            expect(problems).toEqual([]);
        } finally {
            writeFileSync(resolve(evidence, 'console.json'), JSON.stringify(problems));
            await page.screenshot({ path: resolve(evidence, 'final.png') });
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }

        // RC-only FreeText without /AP prints on Current Page, Selected, and Custom 1 at original 360x240 geometry while preserving explicit /AP.
        {
            const evidence = resolve(process.cwd(), `.devkit/print-rc-current-page/browser-${process.pid}`);
            mkdirSync(evidence, { recursive: true });
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 800,
                },
            });
            const problems = collectConsoleProblems(page);
            try {
                await page.addInitScript(() => {
                    Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                    window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                    window.print = () => {
                        const sheets = Array.from(document.querySelectorAll<HTMLImageElement>('.browser-print-page img'), (image) => {
                            if (!image.complete || image.naturalWidth === 0) {
                                throw new Error('An unloaded sheet reached window.print');
                            }
                            const canvas = document.createElement('canvas');
                            canvas.width = image.naturalWidth;
                            canvas.height = image.naturalHeight;
                            const context = canvas.getContext('2d')!;
                            context.drawImage(image, 0, 0);
                            const pixels = context.getImageData(0, 0, canvas.width, canvas.height).data;
                            let darkInTextRect = 0;
                            let darkOutsideTextRect = 0;
                            let cyanInExplicitAp = 0;
                            let redNonPrintInk = 0;
                            let totalNonWhite = 0;
                            for (let y = 0; y < canvas.height; y += 1) {
                                const ny = y / canvas.height;
                                for (let x = 0; x < canvas.width; x += 1) {
                                    const nx = x / canvas.width;
                                    const index = (y * canvas.width + x) * 4;
                                    const r = pixels[index]!;
                                    const g = pixels[index + 1]!;
                                    const b = pixels[index + 2]!;
                                    if (Math.min(r, g, b) < 240) {
                                        totalNonWhite += 1;
                                    }
                                    if (r < 180 && g < 180 && b < 180) {
                                        if (nx >= 0.12 && nx <= 0.88 && ny >= 0.3 && ny <= 0.7) {
                                            darkInTextRect += 1;
                                        } else {
                                            darkOutsideTextRect += 1;
                                        }
                                    }
                                    if (r < 100 && g > 150 && b > 150 && nx <= 0.22 && ny >= 0.72) {
                                        cyanInExplicitAp += 1;
                                    }
                                    if (r > 150 && g < 100 && b < 100) {
                                        redNonPrintInk += 1;
                                    }
                                }
                            }
                            return {
                                width: canvas.width,
                                height: canvas.height,
                                darkInTextRect,
                                darkOutsideTextRect,
                                cyanInExplicitAp,
                                redNonPrintInk,
                                totalNonWhite,
                            };
                        });
                        Reflect.set(window.top!, '__rcPrintSheets', sheets);
                    };
                });

                const pdf = await PDFDocument.create();
                const page1 = pdf.addPage([360, 240]);
                pdf.addPage([360, 240]);
                const explicitAp = pdf.context.register(
                    pdf.context.flateStream('0 1 1 rg 0 0 40 40 re f', {
                        Type: 'XObject',
                        Subtype: 'Form',
                        BBox: [0, 0, 40, 40],
                        Resources: {},
                    }),
                );
                page1.node.set(
                    PDFName.of('Annots'),
                    pdf.context.obj([
                        pdf.context.register(
                            pdf.context.obj({
                                Type: 'Annot',
                                Subtype: 'FreeText',
                                F: 4,
                                Rect: [60, 90, 300, 150],
                                RC: PDFString.of(
                                    '<?xml version="1.0"?><body xmlns="http://www.w3.org/1999/xhtml"><p>Review required</p></body>',
                                ),
                                DA: PDFString.of('/Helv 18 Tf 0 g'),
                            }),
                        ),
                        pdf.context.register(
                            pdf.context.obj({
                                Type: 'Annot',
                                Subtype: 'FreeText',
                                F: 4,
                                Rect: [10, 10, 50, 50],
                                Contents: PDFString.of('Explicit AP overrides text'),
                                DA: PDFString.of('/Helv 12 Tf 1 0 0 rg'),
                                AP: { N: explicitAp },
                            }),
                        ),
                        pdf.context.register(
                            pdf.context.obj({
                                Type: 'Annot',
                                Subtype: 'FreeText',
                                F: 0,
                                Rect: [305, 185, 350, 230],
                                Contents: PDFString.of('Hidden non-printing'),
                                DA: PDFString.of('/Helv 14 Tf 1 0 0 rg'),
                            }),
                        ),
                    ]),
                );
                const bytes = Buffer.from(await pdf.save({ useObjectStreams: false }));
                await openPdfFromChooser(page, {
                    name: 'rc-only-current-page.pdf',
                    mimeType: 'application/pdf',
                    buffer: bytes,
                });
                await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });

                interface IRcSheet {
                    width: number;
                    height: number;
                    darkInTextRect: number;
                    darkOutsideTextRect: number;
                    cyanInExplicitAp: number;
                    redNonPrintInk: number;
                    totalNonWhite: number;
                }
                const readSheets = async () => {
                    await expect
                        .poll(() => page.evaluate(() => Boolean(Reflect.get(window, '__rcPrintSheets'))), { timeout: 20_000 })
                        .toBe(true);
                    return page.evaluate(() => {
                        const sheets = Reflect.get(window, '__rcPrintSheets') as IRcSheet[];
                        Reflect.deleteProperty(window, '__rcPrintSheets');
                        return sheets;
                    });
                };
                const assertPage1Printed = (sheet: IRcSheet, expectedGeometry: 'raw' | 'sheet') => {
                    expect(sheet.darkInTextRect).toBeGreaterThan(2_000);
                    expect(sheet.darkOutsideTextRect).toBe(0);
                    expect(sheet.cyanInExplicitAp).toBeGreaterThan(5_000);
                    expect(sheet.redNonPrintInk).toBe(0);
                    if (expectedGeometry === 'raw') {
                        expect(sheet.width).toBe(Math.ceil(360 * (300 / 72)));
                        expect(sheet.height).toBe(Math.ceil(240 * (300 / 72)));
                    } else {
                        expect(sheet.width / sheet.height).toBeCloseTo(360 / 240, 2);
                    }
                };
                const submitPrintDialog = async (chooseScope: () => Promise<void>) => {
                    await page.getByRole('button', { name: 'Print', exact: true }).click();
                    await chooseScope();
                    await page.getByRole('button', { name: 'Print…', exact: true }).click();
                    return readSheets();
                };

                // 1. Menu Print Current Page -> original 360x240 geometry with RC ink
                await page.getByRole('button', { name: 'File', exact: true }).click();
                await page.getByRole('menuitem', { name: /^Print Current Page/u }).click();
                const menuCurrent = await readSheets();
                expect(menuCurrent).toHaveLength(1);
                assertPage1Printed(menuCurrent[0]!, 'raw');

                // 2. Dialog Current page -> original 360x240 geometry with RC ink
                const dialogCurrent = await submitPrintDialog(async () => {
                    await page.getByRole('radio', { name: /^Current page/u }).click();
                });
                expect(dialogCurrent).toHaveLength(1);
                assertPage1Printed(dialogCurrent[0]!, 'raw');

                // 3. Custom "1" -> original 360x240 geometry with RC ink
                const custom1 = await submitPrintDialog(async () => {
                    await page.getByRole('radio', { name: 'Page range', exact: true }).click();
                    await page.getByRole('dialog').getByRole('textbox').fill('1');
                });
                expect(custom1).toHaveLength(1);
                assertPage1Printed(custom1[0]!, 'raw');

                // 4. Custom "2" -> 1 blank sheet at original 360x240 geometry
                const custom2 = await submitPrintDialog(async () => {
                    await page.getByRole('radio', { name: 'Page range', exact: true }).click();
                    await page.getByRole('dialog').getByRole('textbox').fill('2');
                });
                expect(custom2).toHaveLength(1);
                expect(custom2[0]!.width).toBe(Math.ceil(360 * (300 / 72)));
                expect(custom2[0]!.height).toBe(Math.ceil(240 * (300 / 72)));
                expect(custom2[0]!.totalNonWhite).toBe(0);

                // 5. All -> 2 composed sheets, ink only on page 1
                const allPages = await submitPrintDialog(async () => {
                    await page.getByRole('radio', { name: /^All pages/u }).click();
                });
                expect(allPages).toHaveLength(2);
                assertPage1Printed(allPages[0]!, 'sheet');
                expect(allPages[1]!.totalNonWhite).toBe(0);

                // 6. Custom "1-2" -> 2 composed sheets, ink only on page 1
                const custom12 = await submitPrintDialog(async () => {
                    await page.getByRole('radio', { name: 'Page range', exact: true }).click();
                    await page.getByRole('dialog').getByRole('textbox').fill('1-2');
                });
                expect(custom12).toHaveLength(2);
                assertPage1Printed(custom12[0]!, 'sheet');
                expect(custom12[1]!.totalNonWhite).toBe(0);

                // 7. Selected thumbnail 1 -> 1 sheet at original 360x240 geometry with RC ink
                if (!(await page.locator('[data-thumbnail-page="1"]').first().isVisible())) {
                    await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
                }
                const selectFirst = page.locator(
                    '.workspace-host[data-workspace-active="true"] [data-thumbnail-page="1"] .pdf-thumbnail-selection-toggle',
                );
                await selectFirst.click();
                await expect.poll(() => selectFirst.getAttribute('aria-pressed')).toBe('true');
                const selected1 = await submitPrintDialog(async () => {
                    await page.getByRole('radio', { name: /^Selected pages/u }).click();
                });
                expect(selected1).toHaveLength(1);
                assertPage1Printed(selected1[0]!, 'raw');

                expect(problems).toEqual([]);
            } finally {
                writeFileSync(resolve(evidence, 'console.json'), JSON.stringify(problems));
                await page.context().close();
            }
        }
    });
});
