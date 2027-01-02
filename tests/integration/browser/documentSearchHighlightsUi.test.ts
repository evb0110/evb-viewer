import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import {
    getEarlyPrintModelCodes,
    getOcrModelDownloadUrl,
    OCR_LANGUAGE_MODEL_BYTES,
    OCR_LANGUAGE_MODEL_SHA256,
    type TOcrModelCode,
} from '@contracts/ocrLanguages';
import { pixelChanges } from '@scripts/visual-review/compare';
import { buildPdfWithUnsupportedText } from '@tests/helpers/pdfWithUnsupportedText';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    openPdfFromChooser,
} from './documentLifecycleTestHelpers';
import { installWorkerReplyHold, noiseJpeg, releaseWorkerReplies, type IWorkerReplyHold } from './workerReplyHold';

async function searchFor(page: Page, term: string) {
    const searchInput = page.locator('.document-search-bar input:visible').first();
    if ((await searchInput.count()) === 0) {
        if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
            await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
        }
        await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', { hasText: 'Search' }).first().click();
    }
    await searchInput.fill(term);
    await searchInput.press('Enter');
}

describe('browser document lifecycle UI', () => {
    it('moves the scanned page and current OCR hit together without reflowing text on each pinch step', async () => {
        const pdf = await PDFDocument.load(await readFile('native/pdf-page-ops/tests/fixtures/ocr/legacy-tesseract-layer.pdf'));
        // Put the two OCR lines in the middle of a phone-sized page.
        const first = pdf.getPage(0);
        first.setHeight(850);
        first.translateContent(0, 380);
        const page = await lifecycle.browser.newPage({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 830 } });
        try {
            await openPdfFromChooser(page, { name: 'scan.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
            const sheet = page.locator('.page_container--rendered[data-page="1"]');
            await sheet.locator('canvas').first().waitFor();
            await page.getByRole('button', { name: 'Find…', exact: true }).click();
            const input = page.locator('#editor-global-search-host input');
            await input.fill('searchable');
            await input.press('Enter');
            const hit = sheet.locator('.pdf-search-highlight--current, .pdf-word-box--current').first();
            await hit.waitFor();
            const cdp = await page.context().newCDPSession(page);
            const measure = () =>
                sheet.evaluate((element: HTMLElement) => {
                    const viewport = element.closest('[data-document-viewer-chassis-viewport]')!;
                    return {
                        painted: element.getBoundingClientRect().width,
                        layout: element.offsetWidth,
                        extent: [viewport.scrollWidth, viewport.scrollHeight, viewport.scrollLeft, viewport.scrollTop],
                    };
                });
            const word = (await hit.boundingBox())!;
            const x = Math.round(word.x + word.width / 2);
            const y = Math.round(word.y + word.height / 2);
            const expectHitAtPinchCenter = async () => {
                const mark = (await hit.boundingBox())!;
                expect(Math.abs(mark.x + mark.width / 2 - x)).toBeLessThan(2);
                expect(Math.abs(mark.y + mark.height / 2 - y)).toBeLessThan(2);
            };
            const original = await measure();
            for (const direction of [1, -1]) {
                const start = await measure();
                for (let step = 0; step <= 8; step += 1) {
                    const radius = direction === 1 ? 52 + step * 7 : 108 - step * 7;
                    await cdp.send('Input.dispatchTouchEvent', {
                        type: step === 0 ? 'touchStart' : 'touchMove',
                        touchPoints: [
                            { x: x - radius, y, id: 1 },
                            { x: x + radius, y, id: 2 },
                        ],
                    });
                    if (step === 4 || step === 8) {
                        const preview = await measure();
                        expect(preview.painted / start.painted).toBeCloseTo(radius / (direction === 1 ? 52 : 108), 1);
                        expect(preview.layout).toBe(start.layout);
                        expect(preview.extent).toEqual(start.extent);
                        if (direction === 1) {
                            await expectHitAtPinchCenter();
                        }
                    }
                }
                await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
                const settled = await measure();
                expect(settled.layout).toBe(Math.round(settled.painted));
                expect(settled.painted / original.painted).toBeCloseTo(direction === 1 ? 108 / 52 : 1, 1);
                if (direction === 1) {
                    await hit.waitFor();
                    await expectHitAtPinchCenter();
                    await page.getByRole('button', { name: 'Close search', exact: true }).click();
                    await expect.poll(() => hit.count()).toBe(0);
                }
            }
        } finally {
            await page.close();
        }
    });

    it('anchors a search hit to the saved OCR word on a cropped scan', async () => {
        const pdf = await PDFDocument.load(await readFile('native/pdf-page-ops/tests/fixtures/ocr/legacy-tesseract-layer.pdf'));
        // Exercise small print and force visible-text extraction with a crop.
        const first = pdf.getPage(0);
        const scale = 0.4;
        first.scaleContent(scale, scale);
        first.setCropBox(0, 0, first.getWidth() - 1, first.getHeight() - 1);
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 900 } });
        try {
            await openPdfFromChooser(page, {
                name: 'cropped-scan.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await searchFor(page, 'line');
            await page.locator('.document-search-result:visible').first().click();
            const sheet = page.locator('.page_container[data-page="1"]');
            const hit = sheet.locator('.pdf-word-box--current, .pdf-search-highlight--current').first();
            await hit.waitFor({ state: 'visible' });
            // Independent pdftotext -bbox coordinates for "line" in "Second line of the legacy page".
            const bounds = await hit.evaluate((element, crop) => {
                const layer = element.closest('.page_container')!.querySelector('.text-layer')!.getBoundingClientRect();
                const rect = element.getBoundingClientRect();
                return {
                    left: ((rect.left - layer.left) * crop.width) / layer.width,
                    right: ((rect.right - layer.left) * crop.width) / layer.width,
                    top: ((layer.bottom - rect.top) * crop.height) / layer.height,
                    bottom: ((layer.bottom - rect.bottom) * crop.height) / layer.height,
                };
            }, first.getCropBox());
            expect(bounds.left).toBeCloseTo(68.64 * scale, 1);
            expect(bounds.right).toBeCloseTo(92.16 * scale, 1);
            // The 14pt line sits on a baseline 31.96pt above the page bottom.
            // Cover the capitals and leave room for descenders in the same row.
            const baseline = 31.96 * scale;
            expect(bounds.top - baseline).toBeGreaterThan(13 * scale);
            expect(bounds.top - baseline).toBeLessThan(16 * scale);
            expect(baseline - bounds.bottom).toBeGreaterThan(3 * scale);
            expect(baseline - bounds.bottom).toBeLessThan(6 * scale);
        } finally {
            await page.context().close();
        }
    });

    it('distinguishes the selected sidebar tab in forced colors after focus moves into search', async () => {
        const page = await lifecycle.browser.newPage({ forcedColors: 'active', viewport: { width: 1440, height: 900 } });
        try {
            await openPdfFromChooser(page, 'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf');
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            const tab = page.getByRole('tab', { name: 'Search', exact: true });
            const snapshot = () => tab.screenshot({ animations: 'disabled', scale: 'css' });
            const inactive = await snapshot();
            await searchFor(page, 'no-matches');
            await page.mouse.move(0, 0);
            await page.locator('.document-search-bar input:focus').waitFor();
            expect(await tab.getAttribute('aria-selected')).toBe('true');
            const selected = await snapshot();
            expect(pixelChanges(inactive, selected).pixels).toBeGreaterThan(0);
        } finally {
            await page.context().close();
        }
    });

    it('finds and highlights matches on either side of a page without a usable font encoding', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 900 } });
        try {
            const problems = collectConsoleProblems(page);
            await openPdfFromChooser(page, {
                name: 'partially-readable.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await buildPdfWithUnsupportedText()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible', timeout: 30_000 });
            await searchFor(page, 'readable');
            const hits = page.locator('.document-search-result:visible');
            await expect.poll(() => hits.count(), { timeout: 30_000 }).toBe(3);
            const notice = page.getByText('Some text could not be read. Search results may be incomplete.');
            await notice.waitFor({ state: 'visible' });
            for (const [label, number] of [
                ['Fifth', 5],
                ['Third', 3],
                ['First', 1],
            ] as const) {
                await hits.filter({ hasText: label }).click();
                await page.locator(`.page_container[data-page="${number}"] .pdf-word-box:visible`).first().waitFor();
            }
            await searchFor(page, 'Fifth');
            await expect.poll(() => hits.count()).toBe(1);
            await hits.first().click();
            await page.locator('.page_container[data-page="5"] .pdf-word-box--current:visible').first().waitFor();
            await page
                .locator('.page_container[data-page="5"] .text-layer')
                .getByText('Fifth readable page')
                .first()
                .waitFor({ state: 'attached' });
            await searchFor(page, 'Unknown encoding');
            await expect.poll(() => hits.count()).toBe(0);
            await notice.waitFor({ state: 'visible' });
            expect(problems).toEqual([]);
        } finally {
            await page.context().close();
        }
    });

    it('keeps the current word box on its word while a discrete zoom holds the previous frame', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const sheet = pdf.addPage([612, 792]);
        sheet.drawText('Hold the zebra word steady', { font, size: 18, x: 220, y: 600 });
        // Each zoom level decodes the scan again; held worker replies keep
        // the new paint outstanding, so the previous frame stays on screen.
        sheet.drawImage(await pdf.embedJpg(await noiseJpeg(lifecycle.browser, 1024)), { x: 220, y: 300, width: 200, height: 200 });
        const page = await lifecycle.browser.newPage({ viewport: { width: 1280, height: 900 } });
        await installWorkerReplyHold(page);
        // A fixed zoom keeps the page size when the search panel opens.
        await page.addInitScript(
            ({ site }) => {
                if (location.origin === site && localStorage.getItem('evb-viewer:browser:settings') === null) {
                    localStorage.setItem(
                        'evb-viewer:browser:settings',
                        JSON.stringify({
                            version: 2,
                            authorName: 'User',
                            theme: 'light',
                            locale: 'en',
                            defaultZoomPreset: '100',
                            defaultViewMode: 'single',
                            defaultContinuousScroll: true,
                            defaultAnnotationColor: '#ffd400',
                        }),
                    );
                }
            },
            { site: lifecycle.origin },
        );
        try {
            await openPdfFromChooser(page, { name: 'zoom-word.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) });
            const paper = page.locator('.page_container--rendered[data-page="1"]');
            await paper.locator('canvas').first().waitFor();
            await searchFor(page, 'zebra');
            await page.locator('.document-search-result:visible').first().click();
            await paper.locator('.pdf-word-box--current').waitFor();
            // Sample every frame: the word's text-layer range and its box, both with the hold transform.
            await page.evaluate(() => {
                const samples: Array<{ held: boolean; dx: number; dy: number; dh: number }> = [];
                Reflect.set(window, '__zoomSamples', samples);
                const paper = document.querySelector<HTMLElement>('.page_container[data-page="1"]')!;
                const sample = () => {
                    const box = paper.querySelector('.pdf-word-box--current')?.getBoundingClientRect();
                    const span = [...paper.querySelectorAll('.text-layer span')].find((node) => node.textContent?.includes('zebra'));
                    const text = span?.firstChild;
                    if (box && text) {
                        const range = document.createRange();
                        const start = text.textContent!.indexOf('zebra');
                        range.setStart(text, start);
                        range.setEnd(text, start + 'zebra'.length);
                        const word = range.getBoundingClientRect();
                        // Centre offset in word sizes, and the height ratio.
                        samples.push({
                            held: !!paper.querySelector<HTMLElement>('.page_presentation')!.style.transform,
                            dx: (box.left + box.width / 2 - (word.left + word.width / 2)) / word.width,
                            dy: (box.top + box.height / 2 - (word.top + word.height / 2)) / word.height,
                            dh: box.height / word.height,
                        });
                    }
                    if (samples.length < 60) {
                        requestAnimationFrame(sample);
                    }
                };
                requestAnimationFrame(sample);
            });
            await page.evaluate(() => (Reflect.get(window, '__workerReplyHold') as IWorkerReplyHold).hold());
            await page.locator('#editor-global-toolbar-host button[aria-label^="Zoom In"]:not([disabled])').first().click();
            await page.waitForFunction(() => Reflect.get(window, '__zoomSamples').length >= 60);
            await releaseWorkerReplies(page);
            const samples: Array<{ held: boolean; dx: number; dy: number; dh: number }> = await page.evaluate(() =>
                Reflect.get(window, '__zoomSamples'),
            );
            expect(samples.some((sample) => sample.held)).toBe(true);
            for (const sample of samples) {
                expect(Math.abs(sample.dx), JSON.stringify(sample)).toBeLessThan(0.5);
                expect(Math.abs(sample.dy), JSON.stringify(sample)).toBeLessThan(0.5);
                expect(sample.dh, JSON.stringify(sample)).toBeGreaterThan(0.75);
                expect(sample.dh, JSON.stringify(sample)).toBeLessThan(1.33);
            }
        } finally {
            await page.close();
        }
    });

    // #937: identical lines down a page are separate search text, so each
    // copy is a result with its own box on the page.
    it('finds every copy of a line repeated down the page', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const pdfPage = pdf.addPage([612, 792]);
        for (let line = 0; line < 5; line += 1) {
            pdfPage.drawText('The quick brown fox jumps over the lazy dog near the old stone bridge.', {
                font,
                size: 12,
                x: 72,
                y: 700 - line * 40,
            });
        }
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            const consoleProblems = collectConsoleProblems(page);
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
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
            await (
                await chooserPromise
            ).setFiles({
                name: 'repeated-lines.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });

            await searchFor(page, 'fox');
            await page.locator('.document-search-result:visible').first().click({ timeout: 30_000 });

            await expect
                .poll(
                    () =>
                        page.evaluate(() => ({
                            summary: document.querySelector('.document-search-results-header-summary')?.textContent?.trim() ?? '',
                            boxRows: new Set(
                                Array.from(document.querySelectorAll('.page_container .pdf-word-box'))
                                    .map((box) => box.getBoundingClientRect())
                                    .filter((rect) => rect.width > 0)
                                    .map((rect) => Math.round(rect.top)),
                            ).size,
                        })),
                    { timeout: 30_000 },
                )
                .toEqual({
                    summary: expect.stringMatching(/^5 results\b/u),
                    boxRows: 5,
                });
            expect(consoleProblems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });

    it('omits default-off OCG layers and clipped overflow text from Find and the selectable text layer', async () => {
        const content =
            '/OC /Draft BDC BT /F 10 Tf 20 250 Td (Draft) Tj ET EMC ' +
            'q 0 0 100 100 re W n BT /F 10 Tf 20 180 Td (Overflow) Tj ET Q ' +
            'BT /F 10 Tf 3 Tr 20 50 Td (Printed) Tj ET';
        const objects = [
            '<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [6 0 R] /D << /OFF [6 0 R] >> >> >>',
            '<< /Type /Pages /Count 1 /Kids [3 0 R] >>',
            '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F 4 0 R >> /Properties << /Draft 6 0 R >> >> /Contents 5 0 R >>',
            '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>',
            `<< /Length ${content.length} >>\nstream\n${content}\nendstream`,
            '<< /Type /OCG /Name (Draft) >>',
        ];
        let body = '%PDF-1.5\n';
        const offsets = [0];
        for (let i = 0; i < objects.length; i += 1) {
            offsets.push(Buffer.byteLength(body, 'utf8'));
            body += `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
        }
        const xrefOffset = Buffer.byteLength(body, 'utf8');
        body += `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
        for (let i = 1; i < offsets.length; i += 1) {
            body += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
        }
        body += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;

        const page = await lifecycle.browser.newPage({ viewport: { width: 1_280, height: 900 } });
        const consoleProblems = collectConsoleProblems(page);
        try {
            await openPdfFromChooser(page, {
                name: 'visible-text.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(body, 'utf8'),
            });
            const sheet = page.locator('.page_container--rendered[data-page="1"]');
            await sheet.locator('.text-layer span').first().waitFor({ timeout: 30_000 });
            await expect.poll(() => sheet.locator('.text-layer').innerText()).toContain('Printed');
            const layerText = await sheet.locator('.text-layer').innerText();
            expect(layerText).not.toContain('Draft');
            expect(layerText).not.toContain('Overflow');

            await searchFor(page, 'Printed');
            await expect
                .poll(() => page.locator('.document-search-results-header-summary:visible').first().textContent())
                .toMatch(/^1 result\b/u);

            await searchFor(page, 'Draft');
            await expect.poll(() => page.locator('.document-search-results:visible').first().textContent()).toMatch(/No results/u);

            await searchFor(page, 'Printed');
            await expect
                .poll(() => page.locator('.document-search-results-header-summary:visible').first().textContent())
                .toMatch(/^1 result\b/u);

            await searchFor(page, 'Overflow');
            await expect.poll(() => page.locator('.document-search-results:visible').first().textContent()).toMatch(/No results/u);
            expect(consoleProblems).toEqual([]);
        } finally {
            await page.close();
        }
    });
});

// Browser OCR end to end: the pinned English model is served from the staged
// local tessdata copy (verified against its pinned size and SHA-256, never
// fetched from the network), the WebAssembly Tesseract reads the page and the
// searchable layer is written into the document, so the app's own search finds
// what it recognized.
it('recognizes a scanned page with browser OCR so search finds its words', async () => {
    const startedAt = Date.now();
    const servedModels: Array<{ code: TOcrModelCode; elapsedMs: number }> = [];
    const blockedNetworkRequests: string[] = [];
    let consoleProblems: string[] = [];
    let page: Page | undefined;

    const describePageState = async () => {
        const base = {
            elapsedMs: Date.now() - startedAt,
            servedModels,
            blockedNetworkRequests,
            consoleProblems,
        };
        if (!page || page.isClosed()) {
            return base;
        }
        const dom = await page
            .evaluate(() => {
                const ocrChip = document.querySelector('.document-activity-row[data-activity-kind="ocr"]');
                const statuses = Array.from(document.querySelectorAll('[role="status"], [data-slot="title"]'))
                    .map((node) => node.textContent?.trim() ?? '')
                    .filter((text) => text.length > 0);
                const dialogs = Array.from(document.querySelectorAll('[role="dialog"]'))
                    .map((node) => node.textContent?.trim().slice(0, 200) ?? '')
                    .filter((text) => text.length > 0);
                return {
                    ocrChipText: ocrChip?.textContent?.trim() ?? null,
                    ocrHasWarning: Boolean(ocrChip?.querySelector('.document-activity-outcome-warning')),
                    statuses,
                    dialogs,
                    searchResults: document.querySelector('.document-search-results')?.textContent?.trim() ?? null,
                };
            })
            .catch((inspectError) => ({
                inspectError: inspectError instanceof Error ? inspectError.message : String(inspectError),
            }));
        return { ...base, dom };
    };

    const runStep = async <T>(step: string, action: () => Promise<T>): Promise<T> => {
        try {
            return await action();
        } catch (error) {
            const detail = error instanceof Error ? error.message : String(error);
            const state = await describePageState();
            throw new Error(`Browser OCR search test failed at step "${step}": ${detail}\nState: ${JSON.stringify(state)}`, {
                cause: error,
            });
        }
    };

    try {
        const localModelsByUrl = await runStep('load and verify pinned local OCR model fixtures', async () => {
            const tessdataDir = process.env.EVB_TESSDATA_PATH ?? resolve(process.cwd(), 'resources/tesseract/tessdata');
            const codes: TOcrModelCode[] = ['eng', ...getEarlyPrintModelCodes('eng')];
            const byUrl = new Map<string, { code: TOcrModelCode; bytes: Buffer }>();
            for (const code of codes) {
                const modelPath = resolve(tessdataDir, `${code}.traineddata`);
                if (!existsSync(modelPath)) {
                    throw new Error(
                        `Missing pinned local OCR model at ${modelPath}. ` +
                            'Stage tessdata first (pnpm run fetch:runtime-binaries --tessdata-only) or set EVB_TESSDATA_PATH.',
                    );
                }
                const bytes = await readFile(modelPath);
                expect(bytes.byteLength, `byte length of ${modelPath}`).toBe(OCR_LANGUAGE_MODEL_BYTES[code]);
                expect(createHash('sha256').update(bytes).digest('hex'), `SHA-256 of ${modelPath}`).toBe(OCR_LANGUAGE_MODEL_SHA256[code]);
                byUrl.set(getOcrModelDownloadUrl(code), { code, bytes });
            }
            return byUrl;
        });

        page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        const activePage = page;
        consoleProblems = collectConsoleProblems(activePage);

        await runStep('intercept pinned OCR model routes and block live network fetches', async () => {
            await activePage.context().route(/raw\.githubusercontent\.com|\.traineddata(?:[?#]|$)/u, (route) => {
                const url = route.request().url();
                const entry = localModelsByUrl.get(url);
                if (entry) {
                    servedModels.push({ code: entry.code, elapsedMs: Date.now() - startedAt });
                    return route.fulfill({
                        status: 200,
                        headers: {
                            'access-control-allow-origin': '*',
                        },
                        contentType: 'application/octet-stream',
                        body: entry.bytes,
                    });
                }
                blockedNetworkRequests.push(url);
                return route.abort('blockedbyclient');
            });
        });

        await runStep('open scanned PDF fixture', async () => {
            await openPdfFromChooser(activePage, resolve(process.cwd(), 'tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf'));
        });

        await runStep('wait for first scanned page canvas to render', async () => {
            await activePage.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });
        });

        const searchInput = activePage.locator('.document-search-bar input:visible').first();
        await runStep('confirm scanned page has no searchable text before OCR', async () => {
            await searchFor(activePage, 'survive');
            await expect
                .poll(() => activePage.locator('.document-search-results:visible').first().textContent(), { timeout: 30_000 })
                .toMatch(/No results/u);
        });

        await runStep('open Recognize text (OCR) dialog and start current-page OCR', async () => {
            await activePage.getByRole('button', { name: 'Scan & OCR', exact: true }).click();
            await activePage.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).click();
            const dialog = activePage.getByRole('dialog');
            await dialog.getByRole('combobox', { name: 'Pages', exact: true }).click();
            await activePage.getByRole('option', { name: /^Current page/u }).click();
            await dialog.getByRole('button', { name: /^(Download & start OCR|Start OCR)$/u }).click();
            await dialog.waitFor({ state: 'hidden' });
        });

        await runStep('wait for browser OCR to complete', async () => {
            // Stay inside the 120 s browser-integration testTimeout so a real hang
            // fails inside runStep and reports this step + live state instead of
            // tripping Vitest's silent outer test timeout first.
            const remainingWaitMs = Math.max(1_000, 110_000 - (Date.now() - startedAt));
            await activePage.waitForFunction(
                () => {
                    const ocrChip = document.querySelector('.document-activity-row[data-activity-kind="ocr"]');
                    if (ocrChip?.querySelector('.document-activity-outcome-warning')) {
                        return true;
                    }
                    return ocrChip === null && document.body.innerText.includes('OCR complete');
                },
                undefined,
                { timeout: remainingWaitMs },
            );
            const terminalText = await activePage.locator('body').innerText();
            expect(terminalText).toContain('OCR complete');
            expect(await activePage.locator('.document-activity-row[data-activity-kind="ocr"]').count()).toBe(0);
            expect(servedModels.some((entry) => entry.code === 'eng')).toBe(true);
            expect(blockedNetworkRequests).toEqual([]);
        });

        await runStep('search recognized text and verify match count', async () => {
            // The same query again would step to its next result; start a new search.
            await searchInput.fill('');
            await searchFor(activePage, 'survive');
            await expect
                .poll(
                    async () => {
                        const resultsText = (await activePage.locator('.document-search-results:visible').first().textContent()) ?? '';
                        return Number(/(\d+) results?/u.exec(resultsText)?.[1] ?? 0);
                    },
                    { timeout: 30_000 },
                )
                .toBeGreaterThanOrEqual(20);
            expect(consoleProblems).toEqual([]);
        });
    } finally {
        await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
    }
});
