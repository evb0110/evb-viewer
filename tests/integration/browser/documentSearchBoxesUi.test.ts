import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {
    PDFDict,
    PDFDocument,
    PDFName,
    PDFString,
    StandardFonts,
    beginText,
    endText,
    setFontAndSize,
    setTextMatrix,
    setTextRenderingMode,
    showText,
    TextRenderingMode,
} from 'pdf-lib';
import type {Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {buildSearchMarkerDjvu, MEASURED_SEARCH_MARKER_ORIENTATIONS} from '@tests/helpers/djvuSearchFixture';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import {
    lifecycle,
    readPersistedDocumentBytes,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    openPdfFromChooser,
} from './documentLifecycleTestHelpers';

describe('optional search-cache mutation completion proof', () => {
    it.each(['denied', 'blocked'] as const)(
        'commits and displays rotation while optional cache is %s',
        async (fault) => {
            const pdf = await PDFDocument.create();
            pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
            pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
            const pdfPage = pdf.addPage([612, 792]);
            const font = await pdf.embedFont(StandardFonts.Helvetica);
            pdfPage.drawText('Optional cache rotation proof', {
                x: 72,
                y: 700,
                size: 18,
                font,
            });
            const bytes = Buffer.from(await pdf.save());
            const evidenceDir = resolve(process.cwd(), `.devkit/browser-search-cache-mutation-${process.pid}`);
            mkdirSync(evidenceDir, {recursive: true});
            writeFileSync(resolve(evidenceDir, `${fault}-source.pdf`), bytes);
            let page: Page | undefined;
            try {
                page = await lifecycle.browser.newPage({
                    viewport: {
                        width: 1280,
                        height: 900,
                    },
                });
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
                await (
                    await chooser
                ).setFiles({
                    name: 'optional-cache-rotation.pdf',
                    mimeType: 'application/pdf',
                    buffer: bytes,
                });
                await page.locator('.page_container--rendered[data-page="1"] canvas').first().waitFor({timeout: 30000});
                await page.evaluate(async () => {
                    const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                    if (!(await api.waitForActiveDocumentOpenSettled?.())) {
                        throw new Error('Initial real PDF did not settle');
                    }
                });
                const workingPath = await page.evaluate(() => {
                    const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                    return api.readActiveWorkspaceStateValues?.<{workingCopyPath?: string}>(['workingCopyPath']).workingCopyPath;
                });
                if (!workingPath) {
                    throw new Error('Real working document identity is missing');
                }
                if (!(await page.locator('[data-thumbnail-page="1"]').first().isVisible())) {
                    await page
                        .getByRole('button', {
                            name: 'Toggle Sidebar',
                            exact: true,
                        })
                        .click();
                    await page
                        .getByRole('tab', {
                            name: 'Pages',
                            exact: true,
                        })
                        .click();
                }
                await page.locator('[data-thumbnail-page="1"]').first().waitFor({state: 'visible'});
                await page.evaluate(async (mode) => {
                    const cacheName = 'evb-browser-search-cache-v2';
                    const original = IDBFactory.prototype.open;
                    Reflect.set(window, '__br02CacheRequests', 0);
                    if (mode === 'denied') {
                        IDBFactory.prototype.open = function (name: string, version?: number) {
                            if (name === cacheName) {
                                Reflect.set(window, '__br02CacheRequests', Reflect.get(window, '__br02CacheRequests') + 1);
                                throw new DOMException('BR02 injected optional cache denial', 'SecurityError');
                            }
                            return version === undefined ? original.call(this, name) : original.call(this, name, version);
                        };
                        Reflect.set(window, '__br02ReleaseCache', () => {
                            IDBFactory.prototype.open = original;
                        });
                        return;
                    }
                    await new Promise<void>((resolveDelete, rejectDelete) => {
                        const request = indexedDB.deleteDatabase(cacheName);
                        request.onsuccess = () => resolveDelete();
                        request.onerror = () => rejectDelete(request.error);
                        request.onblocked = () => rejectDelete(new Error('Healthy initial cache retained an unexpected connection'));
                    });
                    const legacy = await new Promise<IDBDatabase>((resolveDb, rejectDb) => {
                        const request = original.call(indexedDB, cacheName, 1);
                        request.onsuccess = () => resolveDb(request.result);
                        request.onerror = () => rejectDb(request.error);
                    });
                    legacy.onversionchange = () => {};
                    IDBFactory.prototype.open = function (name: string, version?: number) {
                        const request = version === undefined ? original.call(this, name) : original.call(this, name, version);
                        if (name === cacheName) {
                            request.onblocked = () => {
                                Reflect.set(window, '__br02CacheRequests', Reflect.get(window, '__br02CacheRequests') + 1);
                            };
                        }
                        return request;
                    };
                    Reflect.set(window, '__br02ReleaseCache', () => {
                        IDBFactory.prototype.open = original;
                        legacy.close();
                    });
                }, fault);
                await page.locator('[data-thumbnail-page="1"]').first().click({button: 'right'});
                await page
                    .getByRole('menuitem', {
                        name: 'Rotate Clockwise',
                        exact: true,
                    })
                    .click();
                let storedBytes: number[] = [];
                await expect
                    .poll(
                        async () => {
                            storedBytes = await readPersistedDocumentBytes(page!, workingPath);
                            if (!storedBytes.length) {
                                return null;
                            }
                            return (await PDFDocument.load(Uint8Array.from(storedBytes))).getPage(0).getRotation().angle;
                        },
                        {timeout: 15000},
                    )
                    .toBe(90);
                writeFileSync(resolve(evidenceDir, `${fault}-committed.pdf`), Buffer.from(storedBytes));
                await expect.poll(() => page!.evaluate(() => Reflect.get(window, '__br02CacheRequests'))).toBeGreaterThan(0);
                writeFileSync(
                    resolve(evidenceDir, `${fault}-committed.json`),
                    JSON.stringify(
                        {
                            workingPath,
                            rotation: 90,
                            problems,
                        },
                        null,
                        2,
                    ),
                );
                await expect
                    .poll(
                        () =>
                            page!
                                .locator('.page_container--rendered[data-page="1"]')
                                .first()
                                .evaluate((element) => {
                                    const r = element.getBoundingClientRect();
                                    return (
                                        r.width > r.height &&
                                        element.querySelector('.textLayer')?.textContent?.includes('Optional cache rotation proof') === true
                                    );
                                }),
                        {timeout: 15000},
                    )
                    .toBe(true);
                expect(await page.locator('.app-toast-failure').count()).toBe(0);
                expect(await page.locator('.page_container--rendered[data-page="1"] .textLayer').first().textContent()).toContain(
                    'Optional cache rotation proof',
                );
                const download = page.waitForEvent('download');
                await page.locator('button[aria-label="Save options"]').first().click();
                await page.getByRole('menuitem', {name: /^Save As/u}).click();
                const savedPath = resolve(evidenceDir, `${fault}-saved.pdf`);
                await (await download).saveAs(savedPath);
                const saved = await PDFDocument.load(readFileSync(savedPath));
                expect(saved.getPage(0).getRotation().angle).toBe(90);
                expect(saved.getPageCount()).toBe(1);
                if (fault === 'denied') {
                    expect(problems.length).toBeGreaterThan(0);
                }
                expect(
                    problems.every((problem) => problem.includes('[search] Optional search-cache invalidation failed')),
                    JSON.stringify(problems),
                ).toBe(true);
                writeFileSync(
                    resolve(evidenceDir, `${fault}-result.json`),
                    JSON.stringify(
                        {
                            workingPath,
                            rotation: 90,
                            savedRotation: saved.getPage(0).getRotation().angle,
                            cacheRequests: await page.evaluate(() => Reflect.get(window, '__br02CacheRequests')),
                            problems,
                        },
                        null,
                        2,
                    ),
                );
            } finally {
                if (page) {
                    await page.screenshot({path: resolve(evidenceDir, `${fault}-final.png`)}).catch(() => {});
                    await page.evaluate(() => Reflect.get(window, '__br02ReleaseCache')?.()).catch(() => {});
                    await page.close();
                }
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        },
        90000,
    );
    describe('rotated search box alignment', () => {
        let evidenceDir = '';
        let page: Page | undefined;
        let problems: string[] = [];

        beforeAll(async () => {
            const pdf = await PDFDocument.create();
            pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
            pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
            const pdfPage = pdf.addPage([612, 792]);
            const font = await pdf.embedFont(StandardFonts.Helvetica);
            pdfPage.drawText('Optional cache rotation proof', {
                x: 72,
                y: 700,
                size: 18,
                font,
            });
            const bytes = Buffer.from(await pdf.save());
            evidenceDir = resolve(process.cwd(), `.devkit/lane-a-1094/browser-${process.pid}`);
            mkdirSync(evidenceDir, {recursive: true});
            writeFileSync(resolve(evidenceDir, 'source.pdf'), bytes);
            page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1280,
                    height: 900,
                },
            });
            problems = collectConsoleProblems(page);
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
            await (
                await chooser
            ).setFiles({
                name: 'rotated-search.pdf',
                mimeType: 'application/pdf',
                buffer: bytes,
            });
            await page.locator('.page_container--rendered[data-page="1"] canvas').first().waitFor({timeout: 30_000});
            await page.evaluate(async () => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                if (!(await api.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('PDF did not settle');
                }
            });
        });

        afterAll(async () => {
            if (!page) {
                return;
            }
            const context = page.context();
            await page.screenshot({path: resolve(evidenceDir, 'final.png')}).catch(() => {});
            await context.close().catch(() => {});
            page = undefined;
        });

        it('keeps rotated search boxes on their words without coordinate warnings', async () => {
            if (!page) {
                throw new Error('Browser page failed to initialize');
            }
            if (!(await page.locator('[data-thumbnail-page="1"]').first().isVisible())) {
                await page
                    .getByRole('button', {
                        name: 'Toggle Sidebar',
                        exact: true,
                    })
                    .click();
                await page
                    .getByRole('tab', {
                        name: 'Pages',
                        exact: true,
                    })
                    .click();
            }
            await page.locator('[data-thumbnail-page="1"]').first().click({button: 'right'});
            await page
                .getByRole('menuitem', {
                    name: 'Rotate Clockwise',
                    exact: true,
                })
                .click();
            await expect
                .poll(
                    () =>
                        page!
                            .locator('.page_container--rendered[data-page="1"]')
                            .first()
                            .evaluate((element) => {
                                const rect = element.getBoundingClientRect();
                                return rect.width > rect.height;
                            }),
                    {timeout: 15_000},
                )
                .toBe(true);
            await page.evaluate(async () => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                if (!(await api.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('Rotated PDF did not settle');
                }
            });
            await page.waitForFunction(
                () => {
                    const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                    return (
                        api.readActiveWorkspaceStateValues?.<{isPageOperationInProgress?: boolean}>(['isPageOperationInProgress'])
                            ?.isPageOperationInProgress === false
                    );
                },
                undefined,
                {timeout: 30_000},
            );
            await page.waitForFunction(
                () => {
                    const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                    return api.getActiveToolbarSnapshot?.()?.initialVisualReady === true;
                },
                undefined,
                {timeout: 30_000},
            );
            await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
            const input = page.locator('.document-search-bar input:visible').first();
            await input.fill('proof');
            expect(await input.inputValue()).toBe('proof');
            writeFileSync(
                resolve(evidenceDir, 'before-enter.json'),
                JSON.stringify(
                    await page.evaluate(() => {
                        const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                        return {
                            toolbar: api.getActiveToolbarSnapshot?.(),
                            state: api.readActiveWorkspaceStateValues?.(['searchQuery', 'isPageOperationInProgress']),
                            input: document.querySelector<HTMLInputElement>('.document-search-bar input')?.value,
                        };
                    }),
                    null,
                    2,
                ),
            );
            await input.press('Enter');
            await expect
                .poll(() => page!.locator('.document-search-results-header-summary').textContent(), {timeout: 30_000})
                .toMatch(/^1 result\b/u);
            await page.locator('.document-search-result:visible').first().click();
            const box = page.locator('.page_container[data-page="1"] .pdf-word-box[data-word="proof"]').first();
            await box.waitFor({state: 'visible'});
            const alignment = await box.evaluate((element) => {
                const container = element.closest('.page_container')!;
                const canvas = container.querySelector('canvas')!;
                const textLayer = container.querySelector('.textLayer')!;
                const walker = document.createTreeWalker(textLayer, NodeFilter.SHOW_TEXT);
                let node: Node | null;
                let wordRange: Range | null = null;
                while ((node = walker.nextNode())) {
                    const at = node.textContent?.indexOf('proof') ?? -1;
                    if (at < 0) {
                        continue;
                    }
                    wordRange = document.createRange();
                    wordRange.setStart(node, at);
                    wordRange.setEnd(node, at + 5);
                    break;
                }
                if (!wordRange) {
                    throw new Error('Rendered proof word is absent');
                }
                const word = wordRange.getBoundingClientRect();
                const highlight = element.getBoundingClientRect();
                const renderedCanvas = canvas.getBoundingClientRect();
                const sx = canvas.width / renderedCanvas.width;
                const sy = canvas.height / renderedCanvas.height;
                const x = Math.floor((word.left - renderedCanvas.left) * sx);
                const y = Math.floor((word.top - renderedCanvas.top) * sy);
                const width = Math.ceil(word.width * sx);
                const height = Math.ceil(word.height * sy);
                const pixels = canvas.getContext('2d')!.getImageData(x, y, width, height).data;
                let darkPixels = 0;
                let paintedPixelsInBox = 0;
                for (let py = 0; py < height; py += 1) {
                    for (let px = 0; px < width; px += 1) {
                        const offset = (py * width + px) * 4;
                        if (pixels[offset]! >= 128 || pixels[offset + 1]! >= 128 || pixels[offset + 2]! >= 128) {
                            continue;
                        }
                        darkPixels += 1;
                        const clientX = renderedCanvas.left + (x + px + 0.5) / sx;
                        const clientY = renderedCanvas.top + (y + py + 0.5) / sy;
                        if (
                            clientX >= highlight.left &&
                            clientX <= highlight.right &&
                            clientY >= highlight.top &&
                            clientY <= highlight.bottom
                        ) {
                            paintedPixelsInBox += 1;
                        }
                    }
                }
                return {
                    word: word.toJSON(),
                    highlight: highlight.toJSON(),
                    darkPixels,
                    paintedPixelsInBox,
                    wordCenterInsideBox:
                        (word.left + word.right) / 2 >= highlight.left &&
                        (word.left + word.right) / 2 <= highlight.right &&
                        (word.top + word.bottom) / 2 >= highlight.top &&
                        (word.top + word.bottom) / 2 <= highlight.bottom,
                    boxCenterInsideWord:
                        (highlight.left + highlight.right) / 2 >= word.left &&
                        (highlight.left + highlight.right) / 2 <= word.right &&
                        (highlight.top + highlight.bottom) / 2 >= word.top &&
                        (highlight.top + highlight.bottom) / 2 <= word.bottom,
                    canvas: {
                        width: canvas.width,
                        height: canvas.height,
                    },
                };
            });
            writeFileSync(resolve(evidenceDir, 'alignment.json'), JSON.stringify(alignment, null, 2));
            writeFileSync(resolve(evidenceDir, 'console-problems.json'), JSON.stringify(problems, null, 2));
            expect(alignment.darkPixels).toBeGreaterThan(0);
            expect(alignment.paintedPixelsInBox).toBeGreaterThan(0);
            expect(alignment.wordCenterInsideBox).toBe(true);
            expect(alignment.boxCenterInsideWord).toBe(true);
            expect(problems).toEqual([]);
        });
    });
});

it.each([false, true])(
    'selects the fragmented second PDF occurrence with trusted search input (regex: %s)',
    async (regex) => {
        const out = resolve(
            process.cwd(),
            '.devkit/core4-r6/app',
            process.env.PROOF_REVISION ?? 'head',
            regex ? 'regex-triple' : 'literal-triple',
        );
        mkdirSync(out, {recursive: true});
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const bold = await pdf.embedFont(StandardFonts.HelveticaBold);
        const sheet = pdf.addPage([612, 792]);
        sheet.drawText('needle', {
            x: 72,
            y: 700,
            font,
            size: 24,
        });
        let x = 72;
        for (const [index, char] of [...'needle'].entries()) {
            const glyphFont = index % 2 ? bold : font;
            sheet.drawText(char, {
                x,
                y: 650,
                font: glyphFont,
                size: 24,
            });
            x += glyphFont.widthOfTextAtSize(char, 24);
        }
        sheet.drawText('needle', {
            x: 72,
            y: 600,
            font,
            size: 24,
        });
        const bytes = Buffer.from(await pdf.save());
        writeFileSync(resolve(out, 'fixture.pdf'), bytes);
        let page: Page | undefined;
        try {
            page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1280,
                    height: 900,
                },
            });
            // Setup supplies the reviewer's known backend extraction coordinates,
            // without geometry, at the result-to-UI boundary. The actual fixture,
            // PDF.js text layer, search controls and compositor remain real.
            await page.route('**/runtime/composables/usePdfSearch.ts*', async (route) => {
                const response = await route.fetch();
                const source = await response.text();
                const marker = 'const mergedResults = response.results.map';
                if (!source.includes(marker)) {
                    throw new Error('Search result setup seam missing');
                }
                const ordinal = 1;
                const start = 7;
                const setup = `response.results = response.results.slice(0, 1).map(result => ({...result, pageNumber: 1, pageMatchIndex: ${ordinal}, matchIndex: ${ordinal}, startOffset: ${start}, endOffset: ${start + 6}, words: undefined, excerpt: {before: '', match: 'needle', after: ''}})); `;
                await route.fulfill({
                    response,
                    body: source.replace(marker, setup + marker),
                });
            });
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
            await (
                await chooser
            ).setFiles({
                name: 'glyph-run-search.pdf',
                mimeType: 'application/pdf',
                buffer: bytes,
            });
            const layer = page.locator('.page_container[data-page="1"] .textLayer').first();
            await page.waitForFunction(
                () =>
                    document.querySelector('.page_container[data-page="1"] .textLayer')?.getAttribute('data-pdf-text-layer-ready') ===
                    'true',
                undefined,
                {timeout: 30000},
            );
            writeFileSync(resolve(out, 'text-runs.json'), JSON.stringify(await layer.locator(':scope > span').allTextContents(), null, 2));
            await page.evaluate(async () => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                if (!(await api.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('PDF did not settle');
                }
            });
            if (
                !(await page
                    .getByRole('tab', {
                        name: 'Search',
                        exact: true,
                    })
                    .isVisible())
            ) {
                await page
                    .getByRole('button', {
                        name: 'Toggle Sidebar',
                        exact: true,
                    })
                    .click();
            }
            await page
                .getByRole('tab', {
                    name: 'Search',
                    exact: true,
                })
                .click();
            if (regex) {
                await page.locator('.document-search-bar button').filter({hasText: '.*'}).click();
            }

            const input = page.locator('.document-search-bar input:visible').first();
            await input.fill('needle');
            await input.press('Enter');
            await expect.poll(() => page!.locator('.document-search-result:visible').count(), {timeout: 30000}).toBe(1);
            await page.locator('.document-search-result:visible').first().click();
            await expect
                .poll(async () => (await layer.locator('.pdf-search-highlight--current').allTextContents()).join(''), {timeout: 10000})
                .toBe('needle');
            const rects = await layer.locator('.pdf-search-highlight--current').evaluateAll((elements) =>
                elements.map((el) => ({
                    text: el.textContent,
                    rect: el.getBoundingClientRect().toJSON(),
                    color: getComputedStyle(el).backgroundColor,
                })),
            );
            expect(rects.every((rect) => rect.rect.width > 0 && rect.color !== 'rgba(0, 0, 0, 0)')).toBe(true);
            expect(rects).toHaveLength(6);
            expect(await layer.locator(':scope > span').last().locator('.pdf-search-highlight').count()).toBe(0);
            writeFileSync(resolve(out, 'paint.json'), JSON.stringify(rects, null, 2));
        } finally {
            if (page) {
                await page.screenshot({path: resolve(out, 'final.png')}).catch(() => {});
                writeFileSync(
                    resolve(out, 'state.json'),
                    JSON.stringify(
                        await page
                            .evaluate(() => ({
                                current: [...document.querySelectorAll('.pdf-search-highlight--current')]
                                    .map((el) => el.textContent)
                                    .join(''),
                                all: [...document.querySelectorAll('.textLayer')].map((el) => el.textContent),
                            }))
                            .catch(() => null),
                        null,
                        2,
                    ),
                );
                await page.close();
            }
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    },
    120000,
);

it.each([
    {
        mode: 'dom',
        query: 'f|if',
        ordinal: 2,
        expected: 'ﬃﬃ',
    },
    {
        mode: 'css',
        query: 'f|if',
        ordinal: 2,
        expected: 'ﬃﬃ',
    },
    {
        mode: 'dom',
        query: 'f',
        ordinal: 3,
        expected: 'ﬃ',
    },
    {
        mode: 'css',
        query: 'f',
        ordinal: 3,
        expected: 'ﬃ',
    },
])(
    'real ligature search preserves text and current identity ($mode, $query)',
    async ({mode, query, ordinal, expected}) => {
        const out = resolve(process.cwd(), '.devkit/core4-r6/app', process.env.PROOF_REVISION ?? 'head', `overlap-${mode}-${ordinal}`);
        mkdirSync(out, {recursive: true});
        // Keep actual ligature glyphs and Unicode source ranges in the public PDF.
        const fontData = readFileSync(resolve(process.cwd(), 'public/fonts/annotation/DejaVuSans.ttf'));
        const tables = new Map<string, number>();
        for (let index = 0; index < fontData.readUInt16BE(4); index += 1) {
            const position = 12 + index * 16;
            tables.set(fontData.toString('ascii', position, position + 4), fontData.readUInt32BE(position + 8));
        }
        const cmap = tables.get('cmap')!;
        let glyph = 0;
        for (let index = 0; index < fontData.readUInt16BE(cmap + 2); index += 1) {
            const subtable = cmap + fontData.readUInt32BE(cmap + 4 + index * 8 + 4);
            if (fontData.readUInt16BE(subtable) !== 12) {
                continue;
            }
            for (let group = 0; group < fontData.readUInt32BE(subtable + 12); group += 1) {
                const position = subtable + 16 + group * 12;
                const start = fontData.readUInt32BE(position);
                const end = fontData.readUInt32BE(position + 4);
                if (start <= 0xfb03 && 0xfb03 <= end) {
                    glyph = fontData.readUInt32BE(position + 8) + 0xfb03 - start;
                }
            }
        }
        if (!glyph) {
            throw new Error('The public DejaVu font has no ffi ligature');
        }
        const head = tables.get('head')!;
        const hhea = tables.get('hhea')!;
        const hmtx = tables.get('hmtx')!;
        const width =
            (1000 * fontData.readUInt16BE(hmtx + Math.min(glyph, fontData.readUInt16BE(hhea + 34) - 1) * 4)) /
            fontData.readUInt16BE(head + 18);
        const pdf = await PDFDocument.create();
        const sheet = pdf.addPage([612, 792]);
        const context = pdf.context;
        const fontFile = context.register(context.flateStream(fontData, {Length1: fontData.length}));
        const descriptor = context.register(
            context.obj({
                Type: 'FontDescriptor',
                FontName: 'DejaVuSans',
                Flags: 4,
                FontBBox: [-1021, -463, 1793, 1232],
                ItalicAngle: 0,
                Ascent: 928,
                Descent: -236,
                CapHeight: 729,
                StemV: 80,
                FontFile2: fontFile,
            }),
        );
        const gidMap = context.register(context.flateStream(Uint8Array.from([0, 0, glyph >> 8, glyph & 255])));
        const descendant = context.register(
            context.obj({
                Type: 'Font',
                Subtype: 'CIDFontType2',
                BaseFont: 'DejaVuSans',
                CIDSystemInfo: {
                    Registry: PDFString.of('Adobe'),
                    Ordering: PDFString.of('Identity'),
                    Supplement: 0,
                },
                FontDescriptor: descriptor,
                DW: 1000,
                W: [1, [width]],
                CIDToGIDMap: gidMap,
            }),
        );
        const toUnicode = context.register(
            context.flateStream(`/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Ligature def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
1 beginbfchar
<0001> <FB03>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end
`),
        );
        const font = context.register(
            context.obj({
                Type: 'Font',
                Subtype: 'Type0',
                BaseFont: 'DejaVuSans',
                Encoding: 'Identity-H',
                DescendantFonts: [descendant],
                ToUnicode: toUnicode,
            }),
        );
        sheet.node.set(PDFName.of('Resources'), context.obj({Font: {F1: font}}));
        sheet.node.addContentStream(context.register(context.flateStream('BT /F1 36 Tf 72 700 Td <00010001> Tj ET')));
        const bytes = Buffer.from(await pdf.save());
        writeFileSync(resolve(out, 'fixture.pdf'), bytes);
        let page: Page | undefined;
        try {
            page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1280,
                    height: 900,
                },
                recordVideo: {dir: out},
            });
            // Geometry-free results exercise the actual text-layer compositor.
            // The matcher still supplies all four real normalized regex ranges.
            await page.route('**/runtime/composables/usePdfSearch.ts*', async (route) => {
                const response = await route.fetch();
                const source = await response.text();
                const marker = 'const mergedResults = response.results.map';
                if (!source.includes(marker)) {
                    throw new Error('Search setup seam missing');
                }
                await route.fulfill({
                    response,
                    body: source.replace(
                        marker,
                        'response.results = response.results.map(result => ({...result, words: undefined})); ' + marker,
                    ),
                });
            });
            await page.addInitScript((mode) => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                window.localStorage.setItem('pdfHighlightMode', mode);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            }, mode);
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
            await (
                await chooser
            ).setFiles({
                name: 'ligature-overlap.pdf',
                mimeType: 'application/pdf',
                buffer: bytes,
            });
            const layer = page.locator('.page_container[data-page="1"] .textLayer').first();
            await page.waitForFunction(
                () =>
                    document.querySelector('.page_container[data-page="1"] .textLayer')?.getAttribute('data-pdf-text-layer-ready') ===
                    'true',
                undefined,
                {timeout: 30000},
            );
            await page.evaluate(async () => {
                if (!(await (Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi).waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('PDF did not settle');
                }
            });
            const before = await layer.textContent();
            expect(before).toBe('ﬃﬃ');
            writeFileSync(
                resolve(out, 'text-before.json'),
                JSON.stringify(
                    {
                        text: before,
                        runs: await layer.locator(':scope > span').allTextContents(),
                    },
                    null,
                    2,
                ),
            );
            if (
                !(await page
                    .getByRole('tab', {
                        name: 'Search',
                        exact: true,
                    })
                    .isVisible())
            ) {
                await page
                    .getByRole('button', {
                        name: 'Toggle Sidebar',
                        exact: true,
                    })
                    .click();
            }
            await page
                .getByRole('tab', {
                    name: 'Search',
                    exact: true,
                })
                .click();
            await page.evaluate(async () => {
                const monitor = Reflect.get(window, '__evbViewerInvariants') as {
                    waitForSettled: (options: {timeoutMs: number}) => Promise<{
                        settled: boolean;
                        reason?: string;
                    }>;
                };
                const outcome = await monitor.waitForSettled({timeoutMs: 10000});
                if (!outcome.settled) {
                    throw new Error(outcome.reason ?? 'Sidebar layout did not settle');
                }
            });
            // Sidebar opening can change fit-width, so sample ink in this layout.
            const inkBounds = await layer.locator(':scope > span').evaluate((span) => {
                const range = document.createRange();
                range.selectNodeContents(span);
                return range.getBoundingClientRect().toJSON();
            });
            await page.locator('.document-search-bar button').filter({hasText: '.*'}).click();
            const input = page.locator('.document-search-bar input:visible').first();
            await input.fill(query);
            await input.press('Enter');
            await expect.poll(() => page!.locator('.document-search-result:visible').count(), {timeout: 30000}).toBe(4);
            await page.locator('.document-search-result:visible').nth(ordinal).click();
            const readCurrent = () =>
                mode === 'dom'
                    ? layer
                          .locator('.pdf-search-highlight--current')
                          .allTextContents()
                          .then((texts) => texts.join(''))
                    : page!.evaluate(() =>
                          [...(CSS.highlights.get('pdf-search-current-match') ?? [])]
                              .filter(
                                  (range, index, ranges) =>
                                      !ranges
                                          .slice(0, index)
                                          .some(
                                              (previous) =>
                                                  previous.startContainer === range.startContainer &&
                                                  previous.startOffset === range.startOffset &&
                                                  previous.endContainer === range.endContainer &&
                                                  previous.endOffset === range.endOffset,
                                          ),
                              )
                              .map((range) => range.toString())
                              .join(''),
                      );
            if (query === 'f') {
                const readCurrentIdentity = () =>
                    page!.evaluate(() => {
                        const layer = document.querySelector('.page_container[data-page="1"] .textLayer')!;
                        const span = layer.querySelector(':scope > span')!;
                        const current = [...(CSS.highlights.get('pdf-search-current-match') ?? [])];
                        const range = current[0];
                        const dom = span.querySelector('.pdf-search-highlight--current');
                        return dom
                            ? {
                                  text: dom.textContent,
                                  preceding: dom.previousSibling?.textContent ?? '',
                              }
                            : {
                                  text: range?.toString(),
                                  preceding: range instanceof Range ? span.textContent?.slice(0, range.startOffset) : '',
                              };
                    });
                // Both ligatures have the same text. Wait until current paint
                // reaches the requested glyph before checking the saved state.
                await expect.poll(readCurrentIdentity, {timeout: 10000}).toEqual({
                    text: 'ﬃ',
                    preceding: 'ﬃ',
                });
            } else {
                await expect.poll(readCurrent, {timeout: 10000}).toBe(expected);
            }
            const state = {
                before,
                after: await layer.textContent(),
                current: await readCurrent(),
                paint: await layer.locator('.pdf-search-highlight').allTextContents(),
            };
            writeFileSync(resolve(out, 'state.json'), JSON.stringify(state, null, 2));
            expect(state.after).toBe(before);
            expect(state.current).toBe(expected);
            const paintBounds =
                mode === 'dom'
                    ? await layer
                          .locator('.pdf-search-highlight')
                          .evaluateAll((elements) => elements.map((element) => element.getBoundingClientRect().toJSON()))
                    : await page.evaluate(() =>
                          [...(CSS.highlights.get('pdf-search-current-match') ?? [])].flatMap((range) =>
                              range instanceof Range ? [range.getBoundingClientRect().toJSON()] : [],
                          ),
                      );
            writeFileSync(
                resolve(out, 'geometry.json'),
                JSON.stringify(
                    {
                        inkBounds,
                        paintBounds,
                    },
                    null,
                    2,
                ),
            );
            expect(
                paintBounds.every((rect) => rect.width > 0 && rect.left >= inkBounds.left - 1 && rect.right <= inkBounds.right + 1),
            ).toBe(true);
        } finally {
            if (page) {
                await page.screenshot({path: resolve(out, 'final.png')}).catch(() => {});
                await page.close();
            }
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    },
    120000,
);

// OCR layers, EVB's own among them, place every glyph with its own text
// matrix in invisible text. Search must read such a layer as words, as the
// desktop's Poppler does, or no word of a recognized scan can be found.
describe('invisible glyph-placed OCR text layer search', () => {
    let page: Page | undefined;
    let consoleProblems: string[] = [];

    beforeAll(async () => {
        const fixture = await PDFDocument.create();
        const font = await fixture.embedFont(StandardFonts.Helvetica);
        const pdfPage = fixture.addPage([612, 792]);
        pdfPage.drawText(' ', {
            font,
            size: 1,
        });
        const fontKey = pdfPage.node.Resources()!.lookup(PDFName.of('Font'), PDFDict).keys()[0]!;
        const operators = [beginText(), setFontAndSize(fontKey, 14), setTextRenderingMode(TextRenderingMode.Invisible)];
        // "Recognized" and "scan" are separated by a gap alone, as in
        // Tesseract's layers; "scan" and "words" by a space glyph.
        let x = 72;
        for (const [index, character] of [...'Recognizedscan words'].entries()) {
            if (index === 'Recognized'.length) {
                x += 14 * 0.3;
            }
            operators.push(setTextMatrix(1, 0, 0, 1, x, 700), showText(font.encodeText(character)));
            x += font.widthOfTextAtSize(character, 14);
        }
        operators.push(endText());
        pdfPage.pushOperators(...operators);

        page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        consoleProblems = collectConsoleProblems(page);
        await openPdfFromChooser(page, {
            name: 'glyph-placed-ocr-layer.pdf',
            mimeType: 'application/pdf',
            buffer: Buffer.from(await fixture.save()),
        });
        await page.locator('.page_container--rendered canvas').first().waitFor({
            state: 'visible',
            timeout: 30_000,
        });
    });

    afterAll(async () => {
        if (!page) {
            return;
        }
        await page
            .context()
            .close()
            .catch(() => {});
        page = undefined;
    });

    it('finds words in an invisible text layer placed glyph by glyph', async () => {
        if (!page) {
            throw new Error('Browser page failed to initialize');
        }
        const searchInput = page.locator('.document-search-bar input:visible');
        if ((await searchInput.count()) === 0) {
            if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
                await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
            }
            await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
        }
        await searchInput.first().fill('Recognized scan');
        await searchInput.first().press('Enter');
        await expect
            .poll(() => page!.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
            .toMatch(/1 result/u);
        expect(await page.locator('.document-search-result:visible .document-search-result-highlight').allTextContents()).toEqual([
            'Recognized scan',
        ]);
        await searchInput.first().fill('Recognizedscan');
        await searchInput.first().press('Enter');
        await expect
            .poll(() => page!.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
            .toMatch(/No results found/u);
        expect(consoleProblems).toEqual([]);
    });
});

it.each([
    {
        label: 'zero-advance accent',
        fixture: 'zero-mark',
        pageNumber: 1,
        query: 'café',
        painted: 'Cafe\u0301',
        regex: false,
    },
    {
        label: 'foreign Arabic',
        fixture: 'foreign-rtl',
        pageNumber: 1,
        query: 'السلام',
        painted: '',
        regex: false,
    },
    {
        label: 'foreign pointed Hebrew',
        fixture: 'foreign-rtl',
        pageNumber: 2,
        query: 'הַקְדְשָה',
        painted: '',
        regex: false,
    },
    {
        label: 'vertical column',
        fixture: 'vertical',
        pageNumber: 1,
        query: '本語',
        painted: '本語',
        regex: false,
    },
    {
        label: 'Unicode property complement',
        fixture: '',
        pageNumber: 1,
        query: '\\P{Ll}+',
        painted: '123',
        regex: true,
    },
])(
    'finds and paints faithful browser search text: $label',
    async ({label, fixture, pageNumber, query, painted, regex}) => {
        const evidence = resolve('.devkit/fixes-14/proof', process.env.PROOF_REVISION ?? 'head', label.replaceAll(' ', '-'));
        mkdirSync(evidence, {recursive: true});
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1280,
                height: 900,
            },
            recordVideo: {dir: evidence},
        });
        try {
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                window.localStorage.setItem('pdfHighlightMode', 'dom');
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            let bytes: Buffer;
            if (fixture) {
                bytes = readFileSync(resolve('tests/fixtures/browser/search', `${fixture}.pdf`));
            } else {
                const pdf = await PDFDocument.create();
                const font = await pdf.embedFont(StandardFonts.Helvetica);
                const sheet = pdf.addPage([612, 792]);
                ['Hello', 'WORLD', '123'].forEach((text, index) =>
                    sheet.drawText(text, {
                        font,
                        x: 72,
                        y: 700 - 50 * index,
                        size: 24,
                    }),
                );
                bytes = Buffer.from(await pdf.save());
            }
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
                name: `${fixture || 'regex'}.pdf`,
                mimeType: 'application/pdf',
                buffer: bytes,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({state: 'visible'});
            if (
                !(await page
                    .getByRole('tab', {
                        name: 'Search',
                        exact: true,
                    })
                    .isVisible())
            ) {
                await page
                    .getByRole('button', {
                        name: 'Toggle Sidebar',
                        exact: true,
                    })
                    .click();
            }
            await page
                .getByRole('tab', {
                    name: 'Search',
                    exact: true,
                })
                .click();
            if (regex) {
                await page.locator('.document-search-bar button[aria-label="Use regular expression"]:visible').click();
            }
            const input = page.locator('.document-search-bar input:visible').first();
            await input.fill(query);
            await input.press('Enter');
            const results = page.locator('.document-search-result:visible');
            if (regex) {
                const excerpts = () => results.locator('.document-search-result-highlight').allTextContents();
                // Property complements also match line separators; the only visible
                // characters they select here must be digits, never either letter line.
                await expect.poll(async () => (await excerpts()).map((text) => text.trim()).filter(Boolean)).toEqual(['123']);
                expect((await excerpts()).every((text) => !/\p{L}/u.test(text))).toBe(true);
                await results.filter({has: page.locator('.document-search-result-highlight', {hasText: '123'})}).click();
            } else {
                await expect.poll(() => results.count()).toBe(1);
                await results.first().click();
            }
            const layer = page.locator(`.page_container[data-page="${pageNumber}"] .textLayer`).first();
            const paint = regex
                ? page.locator(`.page_container[data-page="${pageNumber}"] .pdf-word-box--current`)
                : layer.locator('.pdf-search-highlight--current');
            await expect.poll(() => paint.count()).toBeGreaterThan(0);
            if (painted) {
                await expect
                    .poll(() =>
                        paint.evaluateAll((elements) =>
                            elements.map((element) => (element as HTMLElement).dataset.word ?? element.textContent).join(''),
                        ),
                    )
                    .toBe(painted);
            }
            const target = await page.evaluate<{
                left: number;
                right: number;
                top: number;
                bottom: number;
            }>(`(async () => {
            const {createTextLayerRangeForSearchOccurrence} = await import('/_nuxt/modules/pdf-viewer/engine/search/pdfSearchHighlightDom.ts');
            const layer = document.querySelector('.page_container[data-page="${pageNumber}"] .textLayer');
            const range = createTextLayerRangeForSearchOccurrence(layer, {text: ${JSON.stringify(regex ? painted : query)}, pageMatchIndex: 0});
            if (!range) throw new Error('Intended rendered text range missing');
            return range.getBoundingClientRect().toJSON();
        })()`);
            const geometry = await paint.evaluateAll(
                (
                    marks,
                    target: {
                        left: number;
                        right: number;
                        top: number;
                        bottom: number;
                    },
                ) =>
                    marks.map((mark) => {
                        const rect = mark.getBoundingClientRect();
                        return {
                            text: (mark as HTMLElement).dataset.word ?? mark.textContent,
                            width: rect.width,
                            height: rect.height,
                            intersectsText:
                                Math.min(rect.right, target.right) > Math.max(rect.left, target.left) &&
                                Math.min(rect.bottom, target.bottom) > Math.max(rect.top, target.top),
                            visible: rect.bottom > 0 && rect.top < window.innerHeight,
                        };
                    }),
                target,
            );
            writeFileSync(resolve(evidence, 'geometry.json'), JSON.stringify(geometry, null, 2));
            expect(geometry.every((rect) => rect.width > 0 && rect.height > 0 && rect.intersectsText && rect.visible)).toBe(true);
            await page.screenshot({path: resolve(evidence, 'after.png')});
            if (fixture === 'zero-mark') {
                await input.fill('Cafe');
                await input.press('Enter');
                await expect.poll(() => results.count()).toBe(0);
            }
        } finally {
            await page.close();
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    },
    120000,
);

describe('rotated DjVu search highlight alignment', () => {
    let page: Page;
    let consoleProblems: string[] = [];

    beforeAll(async () => {
        page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        consoleProblems = collectConsoleProblems(page);
        await page.addInitScript(() => {
            Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
            Reflect.set(window, 'showSaveFilePicker', undefined);
            window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
        });
        await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
        await waitForOpenFileReady(page);
        keepFileChooserInterceptionEnabled(page);
    });

    afterAll(async () => {
        await page?.close();
        await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
    });

    it.each(MEASURED_SEARCH_MARKER_ORIENTATIONS)(
        'aligns DjVu search highlight overlay on intrinsic $djvuRotation° CCW orientation',
        async (orientation) => {
            const problemsBefore = consoleProblems.length;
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
                name: `search-marker-rot-${orientation.djvuRotation}.djvu`,
                mimeType: 'image/vnd.djvu',
                buffer: Buffer.from(buildSearchMarkerDjvu(orientation.infoFlag)),
            });

            try {
                const pageImage = page.locator('[data-testid="document-page-source-image"]').first();
                await pageImage.waitFor({state: 'visible'});
                await page.evaluate(async () => {
                    const testApi = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                    if (!(await testApi?.waitForActiveDocumentOpenSettled?.())) {
                        throw new Error('DjVu viewer open did not settle');
                    }
                });

                const searchInput = page.locator('.document-search-bar input:visible').first();
                if ((await searchInput.count()) === 0) {
                    if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
                        await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
                    }
                    await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
                }
                await searchInput.fill('MARKER');
                await searchInput.press('Enter');

                const resultButton = page.locator('.document-search-result:visible').first();
                await resultButton.waitFor({state: 'visible'});
                await resultButton.click();

                const highlight = page.locator('[data-testid="document-page-source-search-highlight"]').first();
                await highlight.waitFor({state: 'visible'});

                const assertAligned = async () => {
                    const geometry = await page.evaluate(() => {
                        const image = document.querySelector('[data-testid="document-page-source-image"]');
                        const mark = document.querySelector('[data-testid="document-page-source-search-highlight"]');
                        if (!image || !mark) {
                            return null;
                        }
                        const imageRect = image.getBoundingClientRect();
                        const markRect = mark.getBoundingClientRect();
                        return {
                            imageWidth: imageRect.width,
                            imageHeight: imageRect.height,
                            left: markRect.left - imageRect.left,
                            top: markRect.top - imageRect.top,
                            right: markRect.right - imageRect.left,
                            bottom: markRect.bottom - imageRect.top,
                        };
                    });
                    expect(geometry).not.toBeNull();
                    const {imageWidth, imageHeight, left, top, right, bottom} = geometry!;
                    expect(imageWidth).toBeGreaterThan(0);
                    expect(imageHeight).toBeGreaterThan(0);
                    expect(Math.abs(left - (orientation.inkEdges.left / orientation.renderWidth) * imageWidth)).toBeLessThanOrEqual(1);
                    expect(Math.abs(top - (orientation.inkEdges.top / orientation.renderHeight) * imageHeight)).toBeLessThanOrEqual(1);
                    expect(Math.abs(right - (orientation.inkEdges.right / orientation.renderWidth) * imageWidth)).toBeLessThanOrEqual(1);
                    expect(Math.abs(bottom - (orientation.inkEdges.bottom / orientation.renderHeight) * imageHeight)).toBeLessThanOrEqual(
                        1,
                    );
                    return imageWidth;
                };

                const initialWidth = await assertAligned();
                if (orientation.djvuRotation === 90) {
                    const zoomIn = page.locator('#editor-global-toolbar-host button[aria-label^="Zoom In"]:not([disabled])').first();
                    await zoomIn.click();
                    await expect.poll(async () => (await pageImage.boundingBox())?.width ?? 0).toBeGreaterThan(initialWidth + 5);
                    await assertAligned();
                }
                expect(consoleProblems.slice(problemsBefore)).toEqual([]);
            } finally {
                const closeTab = page.getByRole('button', {
                    name: 'Close Tab',
                    exact: true,
                });
                if ((await closeTab.count()) > 0) {
                    await closeTab.first().click();
                    await waitForOpenFileReady(page);
                }
            }
        },
    );
});
