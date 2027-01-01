import { readFile, mkdir, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFString } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import type { Page } from 'playwright';
import { getOcrModelDownloadUrl, OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';
import { LOCALE_MESSAGES } from '@i18n-app';
import { inspectLayout } from '@scripts/visual-review/inspect';
import { chooseViewerFile, openBrowserViewer, seedBrowserViewer, settleActiveOpen } from './browserViewer';
import {
    addNote,
    installPickerHandleFixture,
    lifecycle,
    noteTexts,
    openPdfFromChooser,
    readDownloadBytes,
    setViewportSizeAndSettle,
    waitForOpenFileReady,
} from './documentLifecycleTestHelpers';

async function openOcrEngineFixture(page: Page) {
    const [entryBundle, engineWorkerBundle] = await Promise.all([
        build({
            bundle: true,
            format: 'esm',
            platform: 'browser',
            sourcemap: false,
            stdin: {
                contents: [
                    "import {runBrowserEngine} from '@app/platform/browser-api/runBrowserEngine';",
                    "import {runBrowserPdfOperation} from '@app/platform/browser-api/browserPdfOperation';",
                    "import {ensureBrowserOcrModel, readCachedOcrModel} from '@app/platform/browser-api/browserOcrModels';",
                    "import {buildEngineOcrOptions} from '@contracts/ocrJob';",
                    "import {requirePageNumber} from '@contracts/pageNumbers';",
                    'Reflect.set(window, "__evbOcrEngineTestApi", {runBrowserEngine, runBrowserPdfOperation, ensureBrowserOcrModel, readCachedOcrModel, buildEngineOcrOptions, requirePageNumber});',
                ].join('\n'),
                loader: 'ts',
                resolveDir: process.cwd(),
            },
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
            write: false,
        }),
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), 'app/platform/browser-api/engine.worker.ts')],
            format: 'esm',
            platform: 'browser',
            sourcemap: false,
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
            write: false,
        }),
    ]);
    const url = `${lifecycle.origin}/__ocr-engine`;
    await page.route(url, (route) =>
        route.fulfill({
            contentType: 'text/html',
            body: '<!doctype html><html><body>OCR engine<script type="module" src="/__ocr-engine-entry.js"></script></body></html>',
        }),
    );
    await page.route(`${lifecycle.origin}/__ocr-engine-entry.js`, (route) =>
        route.fulfill({
            contentType: 'text/javascript',
            body: entryBundle.outputFiles[0]!.text,
        }),
    );
    await page.route(`${lifecycle.origin}/engine.worker.ts`, (route) =>
        route.fulfill({
            contentType: 'text/javascript',
            body: engineWorkerBundle.outputFiles[0]!.text,
        }),
    );
    await page.goto(url, { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => Boolean(Reflect.get(window, '__evbOcrEngineTestApi')));
}

describe('browser OCR progress', () => {
    it('keeps the OCR frame and Cancel target fixed while the first language inventory resolves', async () => {
        const tall = { width: 1440, height: 1000 };
        const short = { width: 1280, height: 640 };
        const page = await lifecycle.browser.newPage({ viewport: tall, reducedMotion: 'reduce' });
        try {
            await openPdfFromChooser(page, 'tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf');
            await settleActiveOpen(page);
            // Only hold the model-cache inventory, not the UI or its animations.
            await page.evaluate(() => {
                const gate = Promise.withResolvers<void>();
                const open = caches.open.bind(caches);
                caches.open = async (name) => {
                    if (name === 'evb-ocr-models-v1') {
                        await gate.promise;
                    }
                    return open(name);
                };
                window.addEventListener('release-inventory', () => gate.resolve(), { once: true });
            });

            await page.getByRole('button', { name: 'Scan & OCR', exact: true }).click();
            await page.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).click();
            const dialog = page.getByRole('dialog', { name: 'Recognize text' });
            const cancel = dialog.getByRole('button', { name: 'Cancel', exact: true });
            const start = dialog.getByRole('button', { name: /^(Download & start OCR|Start OCR)$/u });
            const frame = async () => ({
                dialog: await dialog.boundingBox(),
                cancel: await cancel.boundingBox(),
                start: await start.boundingBox(),
            });
            await dialog.getByText(LOCALE_MESSAGES.en.ocr.languagePicker.inventoryLoading).waitFor();
            await dialog.evaluate(async (el) => {
                await document.fonts.ready;
                await Promise.all(el.getAnimations().map((animation) => animation.finished));
            });
            expect(await start.isDisabled()).toBe(true);
            const before = await frame();
            await setViewportSizeAndSettle(page, short);
            await cancel.focus();
            const beforeShort = await frame();

            await page.evaluate(() => window.dispatchEvent(new Event('release-inventory')));
            await dialog.getByRole('button', { name: 'Download & start OCR', exact: true }).waitFor();
            expect(await start.isEnabled()).toBe(true);
            expect(await cancel.evaluate((button) => document.activeElement === button)).toBe(true);
            await expect.poll(() => frame()).toEqual(beforeShort);
            await setViewportSizeAndSettle(page, tall);
            await expect.poll(() => frame()).toEqual(before);
            const summary = dialog.locator('.language-summary');
            expect(await summary.textContent()).toContain('English');
            await summary.click();
            const picker = page.getByRole('dialog', { name: 'Recognition languages' });
            const search = picker.getByRole('textbox', { name: LOCALE_MESSAGES.en.ocr.languagePicker.searchPlaceholder });
            await search.waitFor();
            expect(await search.evaluate((field) => document.activeElement === field)).toBe(true);
            const languageFrame = await picker.boundingBox();
            await search.fill('zzzzzz');
            await picker.getByText(LOCALE_MESSAGES.en.ocr.languagePicker.noResults).waitFor();
            expect(await picker.boundingBox()).toEqual(languageFrame);
            expect(await picker.locator('[data-language-code="eng"]').textContent()).toContain('Primary');
            await search.press('Escape');
            await expect.poll(() => search.inputValue()).toBe('');
            await search.press('Escape');
            await summary.waitFor();
            expect(await summary.evaluate((element) => element === document.activeElement)).toBe(true);
            expect(await frame()).toEqual(before);
            await cancel.click();
            await dialog.waitFor({ state: 'hidden' });
        } finally {
            await page.context().close();
        }
    });

    it('stages OCR languages and options until Done, and lets the reader replace a full selection', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 1440, height: 900 } });
        try {
            await openPdfFromChooser(page, 'tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf');
            await settleActiveOpen(page);
            await page.getByRole('button', { name: 'Scan & OCR', exact: true }).click();
            await page.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).click();
            const dialog = page.getByRole('dialog');
            const summary = dialog.getByRole('button', { name: /^Languages/u });
            const done = dialog.getByRole('button', { name: 'Done', exact: true });
            await summary.click();
            const search = dialog.getByRole('textbox', { name: LOCALE_MESSAGES.en.ocr.languagePicker.searchPlaceholder });
            await search.fill('deu');
            await search.press('Enter');
            for (const name of ['Hebrew', 'French']) {
                await dialog.getByRole('checkbox', { name, exact: true }).click();
            }
            await dialog.getByText(LOCALE_MESSAGES.en.ocr.languagePicker.atLimit).waitFor();
            const italian = dialog.getByRole('checkbox', { name: 'Italian', exact: true });
            expect(await italian.isDisabled()).toBe(true);
            await dialog.getByRole('button', { name: 'Remove French', exact: true }).click();
            await italian.click();
            await dialog.getByRole('button', { name: 'Make primary: German', exact: true }).click();
            await done.click();
            expect(await summary.textContent()).toContain('German + 3');
            await summary.click();
            await dialog.getByRole('button', { name: 'Remove German', exact: true }).click();
            await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
            expect(await summary.textContent()).toContain('German + 3');

            const options = dialog.getByRole('button', { name: /^Options/u });
            await options.click();
            await dialog.getByRole('combobox', { name: 'Mode', exact: true }).click();
            await page.getByRole('option', { name: 'Poor scan', exact: true }).click();
            expect(await dialog.getByRole('combobox', { name: 'Image cleanup' }).textContent()).toContain('Clean scan');
            await done.click();
            expect(await options.textContent()).toContain('Poor scan · Clean scan');
            await options.click();
            await dialog.getByRole('button', { name: 'Use defaults', exact: true }).click();
            await done.click();
            expect(await options.textContent()).toContain('Balanced');
            expect(await options.textContent()).not.toContain('Clean scan');
        } finally {
            await page.context().close();
        }
    });

    it('fits the French page options and language search on a phone and labels the download group in French', async () => {
        const page = await lifecycle.browser.newPage({ isMobile: true, hasTouch: true, viewport: { width: 390, height: 844 } });
        try {
            const { toolbar, ocr, common, sidebar } = LOCALE_MESSAGES.fr;
            await seedBrowserViewer(page, lifecycle.origin, { locale: 'fr', theme: 'light', uiScale: 'default' });
            await openBrowserViewer(page, lifecycle.origin);
            await chooseViewerFile(page, 'tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf', toolbar.openPdf);
            await settleActiveOpen(page);
            await page.getByRole('button', { name: toolbar.moreTools, exact: true }).click();
            await page.getByRole('menuitem', { name: toolbar.recognizeText, exact: true }).click();
            const dialog = page.getByRole('dialog').last();
            // On a phone OCR summarizes the languages and opens them as their own page.
            const languages = dialog.getByRole('button', { name: new RegExp(ocr.languages) });
            await languages.waitFor();
            await page.evaluate(async () => {
                await document.fonts.ready;
            });
            await dialog.getByRole('combobox', { name: sidebar.pages, exact: true }).click();
            const option = page.getByRole('option', { name: ocr.customRange, exact: true });
            const lines = await option
                .getByText(ocr.customRange, { exact: true })
                .evaluate((el) => el.getBoundingClientRect().height / parseFloat(getComputedStyle(el).lineHeight));
            expect.soft(Math.round(lines)).toBeLessThanOrEqual(2);
            await option.click();
            const range = dialog.getByRole('textbox', { name: ocr.customRange, exact: true });
            await expect.poll(() => range.evaluate((field) => document.activeElement === field)).toBe(true);
            await range.fill('1-3');
            expect(await dialog.locator('.ocr-start').isDisabled()).toBe(true);
            expect(await range.getAttribute('aria-invalid')).toBe('true');
            await range.fill('1-2');
            await expect.poll(() => dialog.locator('.ocr-start').isEnabled()).toBe(true);
            await languages.click();
            const name = ocr.languagePicker.searchPlaceholder;
            const input = dialog.getByRole('textbox', { name, exact: true });
            await input.click();
            expect(await input.getAttribute('placeholder')).toBeTruthy();
            expect.soft(await page.evaluate(inspectLayout)).not.toContainEqual(expect.stringContaining(name));
            expect(await dialog.getByRole('group', { name: ocr.languageModelState.missing, exact: true }).isVisible()).toBe(true);
            await dialog.getByRole('button', { name: common.back, exact: true }).click();
            await languages.waitFor();
            await page.getByRole('dialog', { name: ocr.runTitle }).getByRole('button', { name: common.close, exact: true }).click();
            await page.getByRole('dialog', { name: ocr.runTitle }).waitFor({ state: 'hidden' });
        } finally {
            await page.context().close();
        }
    });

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
            await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });
            await page.getByRole('button', { name: 'Scan & OCR', exact: true }).click();
            await page.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).click();
            const dialog = page.getByRole('dialog');
            await dialog.locator('.language-summary').click();
            await dialog.getByRole('checkbox', { name: 'Hebrew', exact: true }).click({ timeout: 15_000 });
            await dialog.getByRole('button', { name: 'Remove English', exact: true }).click({ timeout: 15_000 });
            await dialog.getByRole('button', { name: 'Done', exact: true }).click();
            expect(await dialog.locator('.language-summary').textContent()).toContain('Hebrew');
            const ocrStartedAt = Date.now();
            await dialog.getByRole('button', { name: /^(Download & start OCR|Start OCR)$/u }).click();
            await dialog.waitFor({ state: 'hidden' });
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
                    { timeout: 90_000 },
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
                await mkdir(evidence, { recursive: true });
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
                    await searchPage.screenshot({ path: join(evidence, 'saved-hebrew-search.png') });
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
        try {
            await page.route('**/eng.traineddata', (route) =>
                route.fulfill({ path: join(process.cwd(), 'resources/tesseract/tessdata/eng.traineddata') }),
            );
            await page.route('**/ocr-pixels.pdf', (route) => route.fulfill({ path: fixturePath }));
            await openOcrEngineFixture(page);
            const outputs = await page.evaluate(
                async ({ renderDpi }) => {
                    const {
                        runBrowserEngine,
                        runBrowserPdfOperation,
                        ensureBrowserOcrModel,
                        readCachedOcrModel,
                        buildEngineOcrOptions,
                        requirePageNumber,
                    } = Reflect.get(window, '__evbOcrEngineTestApi') as {
                        runBrowserEngine: (
                            job: { kind: 'ocr'; options: unknown },
                            inputs: readonly Blob[],
                            options: { signal: AbortSignal },
                        ) => Promise<{ output: Blob | null; report: unknown }>;
                        runBrowserPdfOperation: typeof import('@app/platform/browser-api/browserPdfOperation').runBrowserPdfOperation;
                        ensureBrowserOcrModel: (lang: string, options: { signal: AbortSignal }) => Promise<unknown>;
                        readCachedOcrModel: (lang: string, signal: AbortSignal) => Promise<Uint8Array<ArrayBuffer>>;
                        buildEngineOcrOptions: typeof import('@contracts/ocrJob').buildEngineOcrOptions;
                        requirePageNumber: typeof import('@contracts/pageNumbers').requirePageNumber;
                    };
                    const signal = new AbortController().signal;
                    await ensureBrowserOcrModel('eng', { signal });
                    const modelBytes = await readCachedOcrModel('eng', signal);
                    const modelBlob = new Blob([modelBytes], { type: 'application/octet-stream' });
                    const sourceBlob = await (await fetch('/ocr-pixels.pdf')).blob();
                    const output: string[] = [];
                    for (let index = 0; index < 4; index += 1) {
                        const originalCanvas = globalThis.OffscreenCanvas;
                        let result: { output: Blob | null; report: unknown };
                        try {
                            if (index === 0) {
                                Reflect.set(globalThis, 'OffscreenCanvas', undefined);
                            }
                            const options = buildEngineOcrOptions(
                                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                                {
                                    renderDpi,
                                    qualityProfile: index === 2 ? 'poor-scan' : 'balanced',
                                    supersessionPolicy: 'replace-all',
                                    replaceAllAcknowledged: true,
                                },
                                ['eng'],
                            );
                            result = await runBrowserEngine({ kind: 'ocr', options }, [sourceBlob, modelBlob], { signal });
                        } finally {
                            Reflect.set(globalThis, 'OffscreenCanvas', originalCanvas);
                        }
                        if (!result.output) {
                            throw new Error(`OCR engine produced no output: ${JSON.stringify(result.report)}`);
                        }
                        const text = await runBrowserPdfOperation(
                            { operation: 'readViewerData', afterPage: 0, payload: { kind: 'text', pageNumber: 1, options: {} } },
                            [result.output],
                            { signal },
                        );
                        output.push(JSON.stringify(text.report.data));
                    }
                    return output;
                },
                { renderDpi: dpi },
            );
            expect(outputs[0]).toMatch(/lantern/iu);
            // Includes every recognized word and its PDF box geometry across repeated runs.
            expect(outputs[1]).toBe(outputs[0]);
            expect(outputs[3]).toBe(outputs[0]);
            expect(outputs[2]).toMatch(/lantern/iu);
        } finally {
            await page.context().close();
        }
    });

    it('keeps accepted note, bookmark, and page-label edits through OCR, Save, Undo, and Save', async () => {
        const fileName = 'ocr-save-undo-metadata.pdf';
        const fixtureBytes = await readFile(join(process.cwd(), 'tests/fixtures/release/packaged-core-ocr-smoke.pdf'));
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 800 } });
        const noteText = 'Accepted OCR note';
        const bookmarkTitle = 'Accepted OCR bookmark';
        const labelPrefix = 'Accepted-';
        try {
            await context.addInitScript(installPickerHandleFixture);
            await context.addInitScript((name) => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showOpenFilePicker', async () => [new File([], name)]);
            }, fileName);
            const page = await context.newPage();
            const engModelPath = join(process.cwd(), 'resources/tesseract/tessdata/eng.traineddata');
            const engModelBytes = existsSync(engModelPath)
                ? await readFile(engModelPath)
                : Buffer.from(await (await fetch(getOcrModelDownloadUrl('eng'))).arrayBuffer());
            await page.route('**/eng.traineddata', (route) =>
                route.fulfill({
                    contentType: 'application/octet-stream',
                    body: engModelBytes,
                }),
            );
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await page.evaluate(
                async ({ name, content }) => {
                    const output = await (
                        await (await navigator.storage.getDirectory()).getFileHandle(name, { create: true })
                    ).createWritable();
                    await output.write(Uint8Array.from(content));
                    await output.close();
                },
                { name: fileName, content: Array.from(fixtureBytes) },
            );
            await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
            await settleActiveOpen(page);
            await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });

            await addNote(page, noteText, { x: 180, y: 180 });

            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await page.getByRole('tab', { name: 'Bookmarks', exact: true }).click();
            await page.locator('.document-bookmarks-toolbar__actions button').first().click();
            await page.getByRole('button', { name: 'Add first bookmark', exact: true }).click();
            const bookmarkInput = page.locator('.pdf-bookmark-item-input');
            await bookmarkInput.waitFor({ state: 'visible' });
            await bookmarkInput.fill(bookmarkTitle);
            await bookmarkInput.press('Enter');
            await expect.poll(() => page.locator('.pdf-bookmark-item-row').filter({ hasText: bookmarkTitle }).count()).toBeGreaterThan(0);

            await page.getByRole('tab', { name: 'Pages', exact: true }).click();
            const disclosure = page.locator('.pdf-sidebar-pages-disclosure').first();
            if ((await disclosure.getAttribute('aria-expanded')) !== 'true') {
                await disclosure.click();
            }
            await page.locator('#page-label-prefix-input').fill(labelPrefix);
            await page.locator('.pdf-sidebar-pages-primary-button').click();
            await expect.poll(() => page.locator('.page-controls-current-primary').textContent()).toBe(`${labelPrefix}1`);

            await page.getByRole('button', { name: 'Scan & OCR', exact: true }).click();
            await page.getByRole('menuitem', { name: 'Recognize text (OCR)…', exact: true }).click();
            const dialog = page.getByRole('dialog');
            await dialog.getByRole('button', { name: /^(Download & start OCR|Start OCR)$/u }).click();
            await dialog.waitFor({ state: 'hidden' });
            await page.waitForFunction(
                () =>
                    document.querySelector('.document-activity-row[data-activity-kind="ocr"]') === null &&
                    document.body.innerText.includes('OCR complete - PDF is now searchable'),
                undefined,
                { timeout: 90_000 },
            );

            await expect
                .poll(() => page.locator('.page_container[data-page="1"] .text-layer').innerText(), { timeout: 30_000 })
                .toMatch(/lantern/iu);
            expect(await page.locator('.page-controls-current-primary').textContent()).toBe(`${labelPrefix}1`);
            await page.getByRole('tab', { name: 'Bookmarks', exact: true }).click();
            await expect
                .poll(() => page.locator('.pdf-bookmark-item-row, .document-bookmark-item__row').filter({ hasText: bookmarkTitle }).count())
                .toBeGreaterThan(0);

            const saveButton = page.locator('.save-split-primary').first();
            const saveAndVerifyMetadata = async () => {
                await expect.poll(() => saveButton.isDisabled(), { timeout: 15_000 }).toBe(false);
                await saveButton.click();
                await expect.poll(() => saveButton.getAttribute('aria-busy'), { timeout: 15_000 }).toBe('false');
                await expect.poll(() => saveButton.isDisabled(), { timeout: 15_000 }).toBe(true);
                const bytes = await page.evaluate(async (name) => {
                    const file = await (await (await navigator.storage.getDirectory()).getFileHandle(name)).getFile();
                    return Array.from(new Uint8Array(await file.arrayBuffer()));
                }, fileName);
                const saved = await PDFDocument.load(Uint8Array.from(bytes));
                expect(noteTexts(saved, '/Text')).toContain(noteText);
                const firstOutline = saved.catalog.lookup(PDFName.of('Outlines'), PDFDict).lookup(PDFName.of('First'), PDFDict);
                expect(firstOutline.lookup(PDFName.of('Title'), PDFString, PDFHexString).decodeText()).toBe(bookmarkTitle);
                const firstLabelDict = saved.catalog
                    .lookup(PDFName.of('PageLabels'), PDFDict)
                    .lookup(PDFName.of('Nums'), PDFArray)
                    .lookup(1, PDFDict);
                expect(firstLabelDict.lookup(PDFName.of('P'), PDFString, PDFHexString).decodeText()).toBe(labelPrefix);
            };

            await saveAndVerifyMetadata();
            const undoButton = page.locator('#editor-global-toolbar-host button[aria-label^="Undo"]:not([disabled])').first();
            await undoButton.waitFor({ state: 'visible' });
            await undoButton.click();
            await expect
                .poll(() => page.locator('.page_container[data-page="1"] .text-layer').innerText(), { timeout: 30_000 })
                .not.toMatch(/lantern/iu);
            expect(await page.locator('.page-controls-current-primary').textContent()).toBe(`${labelPrefix}1`);
            await expect
                .poll(() => page.locator('.pdf-bookmark-item-row, .document-bookmark-item__row').filter({ hasText: bookmarkTitle }).count())
                .toBeGreaterThan(0);

            await saveAndVerifyMetadata();
        } finally {
            await context.close();
        }
    });
});
