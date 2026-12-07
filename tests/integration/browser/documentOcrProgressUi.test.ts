import {readFile, mkdir, writeFile} from 'node:fs/promises';
import {existsSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import type {Page} from 'playwright';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';
import {getOcrModelDownloadUrl, OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256} from '@contracts/ocrLanguages';
import {lifecycle, openPdfFromChooser, readDownloadBytes} from './documentLifecycleTestHelpers';

async function openOcrEngineFixture(page: Page) {
    const url = `${lifecycle.origin}/__ocr-engine`;
    await page.route(url, (route) =>
        route.fulfill({
            contentType: 'text/html',
            body: '<!doctype html><html><body>OCR engine</body></html>',
        }),
    );
    await page.goto(url, {waitUntil: 'domcontentloaded'});
}

describe('browser OCR progress', () => {
    it('finds Hebrew OCR words through UI search after language selection and save', async () => {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1440,
                height: 900,
            },
        });
        let reopened: Page | undefined;
        try {
            // Provision the exact model before app work. A cold CI archive must
            // not turn a fixture download failure into an OCR completion timeout.
            const model = join(process.cwd(), 'resources/tesseract/tessdata/heb.traineddata');
            let modelBytes: Buffer;
            if (existsSync(model)) {
                modelBytes = await readFile(model);
            } else {
                const response = await fetch(getOcrModelDownloadUrl('heb'));
                expect(response.ok, `Hebrew model fixture download: HTTP ${response.status}`).toBe(true);
                modelBytes = Buffer.from(await response.arrayBuffer());
            }
            expect(modelBytes.byteLength).toBe(OCR_LANGUAGE_MODEL_BYTES.heb);
            expect(createHash('sha256').update(modelBytes).digest('hex')).toBe(OCR_LANGUAGE_MODEL_SHA256.heb);
            await page.route('**/heb.traineddata', (route) =>
                route.fulfill({
                    contentType: 'application/octet-stream',
                    body: modelBytes,
                }),
            );
            // Fixed pixels keep niqqud recognition independent of host font rasterization.
            await openPdfFromChooser(page, {
                name: 'hebrew-scan.png',
                mimeType: 'image/png',
                buffer: await readFile(join(process.cwd(), 'tests/fixtures/browser/rtl-ocr/pointed-hebrew-scan.png')),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 30_000});
            await page
                .getByRole('button', {
                    name: 'OCR',
                    exact: true,
                })
                .click();
            const dialog = page.getByRole('dialog');
            await dialog.getByText('Hebrew', {exact: true}).click({timeout: 15_000});
            await dialog.getByText('English', {exact: true}).click({timeout: 15_000});
            const ocrStartedAt = Date.now();
            await dialog.getByRole('button', {name: /^(Download and start OCR|Start OCR)$/u}).click();
            await dialog.waitFor({state: 'hidden'});
            const completionText = 'OCR complete - PDF is now searchable';
            let terminalText = '';
            try {
                await page.waitForFunction(
                    (expected: string) => {
                        const ocrChip = document.querySelector('.document-activity-row[data-activity-kind="ocr"]');
                        const settledWarning = ocrChip?.querySelector('.document-activity-outcome-warning');
                        if (settledWarning) {
                            return true;
                        }
                        return ocrChip === null && document.body.innerText.includes(expected);
                    },
                    completionText,
                    {timeout: 90_000},
                );
            } finally {
                terminalText = await page.locator('body').innerText();
                console.log(
                    'Hebrew OCR terminal',
                    JSON.stringify({
                        elapsedMs: Date.now() - ocrStartedAt,
                        hasCompletion: terminalText.includes(completionText),
                    }),
                );
            }
            expect(terminalText).toContain(completionText);
            expect(await page.locator('.document-activity-row[data-activity-kind="ocr"]').count()).toBe(0);
            const download = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            const saved = await readDownloadBytes(await download);
            const evidence = process.env.EVB_HEBREW_OCR_EVIDENCE_DIR;
            if (evidence) {
                await mkdir(evidence, {recursive: true});
                await writeFile(join(evidence, 'hebrew-saved.pdf'), saved);
            }
            // A fresh page proves search reads the downloaded PDF's OCR layer.
            reopened = await lifecycle.browser.newPage({
                viewport: {
                    width: 1440,
                    height: 900,
                },
            });
            const searchPage = reopened;
            await openPdfFromChooser(searchPage, {
                name: 'hebrew-saved.pdf',
                mimeType: 'application/pdf',
                buffer: saved,
            });
            await searchPage.locator('.page_container--rendered canvas').first().waitFor();
            const searchTab = searchPage.getByRole('tab', {
                name: 'Search',
                exact: true,
            });
            if (!(await searchTab.isVisible())) {
                await searchPage
                    .getByRole('button', {
                        name: 'Toggle Sidebar',
                        exact: true,
                    })
                    .click();
            }
            await searchTab.click();
            const input = searchPage.locator('.document-search-bar input:visible').first();
            await input.pressSequentially('הַקְדְשָה');
            await input.press('Enter');
            try {
                await expect.poll(() => searchPage.locator('.document-search-results').innerText()).toContain('1 result for “הַקְדְשָה”');
            } finally {
                if (evidence) {
                    await searchPage.screenshot({path: join(evidence, 'saved-hebrew-search.png')});
                }
            }
        } finally {
            await reopened?.context().close();
            await page.context().close();
        }
        // OCR may take its full 90 s; opening, saving, reopening and searching take about 10 s more.
    });

    it('preserves recognized words and boxes across tiled pixels, warm engines and changed recipes', async () => {
        const page = await lifecycle.browser.newPage();
        const fixturePath = join(process.cwd(), 'tests/fixtures/release/packaged-core-ocr-smoke.pdf');
        const fixture = await PDFDocument.load(await readFile(fixturePath));
        const dpi = Math.ceil((4200 / fixture.getPage(0).getWidth()) * 72);
        const pass = (poorScan: boolean) =>
            createTesseractPassPlan({
                outputBase: '/work/out',
                languages: ['eng'],
                dpi,
                options: {qualityProfile: poorScan ? 'poor-scan' : 'balanced'},
            });
        try {
            await page.route('**/eng.traineddata', (route) =>
                route.fulfill({path: join(process.cwd(), 'resources/tesseract/tessdata/eng.traineddata')}),
            );
            await page.route('**/ocr-pixels.pdf', (route) => route.fulfill({path: fixturePath}));
            await openOcrEngineFixture(page);
            const outputs = await page.evaluate<string[]>(`(async () => {
                const {getPdfjsLib} = await import('/_nuxt/platform/browser-api/browserPdfjsDocumentInit.ts');
                const {renderBrowserOcrRaster} = await import('/_nuxt/platform/browser-api/browserOcrRaster.ts');
                const {runBrowserOcrEngine} = await import('/_nuxt/platform/browser-api/browserOcrEngineClient.ts');
                const {ensureBrowserOcrModel} = await import('/_nuxt/platform/browser-api/browserOcrModels.ts');
                const signal = new AbortController().signal;
                await ensureBrowserOcrModel('eng', {signal});
                const lib = await getPdfjsLib();
                const task = lib.getDocument({data: new Uint8Array(await (await fetch('/ocr-pixels.pdf')).arrayBuffer())});
                const output = [];
                try {
                    const pdf = await task.promise;
                    const source = await pdf.getPage(1);
                    for (let index = 0; index < 4; index += 1) {
                        const originalCanvas = globalThis.OffscreenCanvas;
                        let raster;
                        try {
                            if (index === 0) Reflect.set(globalThis, 'OffscreenCanvas', undefined);
                            raster = await renderBrowserOcrRaster(source, ${dpi}, signal);
                        } finally {
                            Reflect.set(globalThis, 'OffscreenCanvas', originalCanvas);
                        }
                        const result = await runBrowserOcrEngine({
                            image: raster.image,
                            passes: [index === 2 ? ${JSON.stringify(pass(true))} : ${JSON.stringify(pass(false))}],
                        }, signal);
                        output.push(new TextDecoder().decode(result.passes[0].outputs[0]));
                    }
                    return output;
                } finally { await task.destroy(); }
            })()`);
            expect(outputs[0]).toMatch(/lantern/iu);
            // Includes every character, word box and confidence value. This also
            // catches Tesseract dropping SIMD after its first warm CLI call.
            expect(outputs[1]).toBe(outputs[0]);
            expect(outputs[3]).toBe(outputs[0]);
            expect(outputs[2]).toMatch(/lantern/iu);
        } finally {
            await page.context().close();
        }
    });
});
