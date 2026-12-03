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

describe('browser document lifecycle UI', () => {
    it('finds a regex match past empty PDF pages while the worker is still starting', async () => {
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            const consoleProblems = collectConsoleProblems(page);
            // A first search on a hosted page fetches the worker over the
            // network. Holding that fetch past the 250 ms matching budget
            // checks that the budget counts matching and not worker start-up.
            await page.route(
                (url) => url.pathname.includes('browserSearch.worker'),
                async (route) => {
                    await new Promise((resolveDelay) => setTimeout(resolveDelay, 1_500));
                    await route.continue();
                },
            );
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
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
            const fixture = await PDFDocument.load(readFileSync(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf')));
            fixture.insertPage(0, [612, 792]);
            fixture.insertPage(2, [612, 792]);
            fixture.addPage([612, 792]);
            await (
                await chooserPromise
            ).setFiles({
                name: 'empty-pages-search.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await fixture.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });

            const regexToggle = page.locator('.document-search-bar button[aria-label="Use regular expression"]:visible');
            if ((await regexToggle.count()) === 0) {
                if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
                    await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
                }
                await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
            }
            await regexToggle.first().click();
            const searchInput = page.locator('.document-search-bar input:visible').first();
            await searchInput.fill('Ara\\w+');
            await searchInput.press('Enter');

            await expect
                .poll(() => page.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
                .toMatch(/1 result|Search unavailable/u);
            expect(await page.locator('.document-search-result:visible .document-search-result-highlight').allTextContents()).toEqual([
                'Arabic',
            ]);
            expect(consoleProblems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);

    it('keeps known PDF regex hits when another document cancels its search', async () => {
        const releaseWorker = Promise.withResolvers<undefined>();
        try {
            const page = await lifecycle.browser.newPage();
            await page.addInitScript(() => {
                // Both held requests must be admitted by the two-slot worker pool.
                Object.defineProperty(navigator, 'hardwareConcurrency', {get: () => 4});
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            const bytes = [...readFileSync(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'))];
            await page.evaluate(`(async () => {
                const {browserDocumentStore} = await import('/_nuxt/platform/browserDocumentStore.ts');
                const {createBrowserSearchCapability} = await import('/_nuxt/platform/browser-api/createBrowserSearchCapability.ts');
                const {capability} = createBrowserSearchCapability();
                const refs = [];
                for (const name of ['first.pdf', 'other.pdf']) refs.push(await browserDocumentStore.createStoredDocument(name, Uint8Array.from(${JSON.stringify(bytes)}), {
                    mimeType: 'application/pdf', kind: 'source', retention: 'transient', saveKind: 'pdf',
                }));
                const control = await capability.run(refs[1], 'Arabic');
                if (!control.results.some(hit => hit.excerpt.match === 'Arabic')) throw new Error('PDF text control did not contain Arabic');
                window.__searchPosted = 0;
                const post = Worker.prototype.postMessage;
                Worker.prototype.postMessage = function(message, options) {
                    if (message.type === 'matchPageText' || message.type === 'search') {
                        window.__searchPosted += 1;
                    }
                    return post.call(this, message, options);
                };
                const controls = document.createElement('div');
                controls.style.cssText = 'position:fixed;left:16px;top:16px;z-index:2147483647;background:white;color:black;padding:8px';
                controls.innerHTML = '<button id="search-first">Search first PDF</button><button id="search-other">Search other PDF</button><button id="search-cancel-first">Cancel first search</button><output id="search-first-result">Ready</output><output id="search-other-result">Ready</output>';
                document.body.prepend(controls);
                refs.forEach((ref, index) => {
                    const name = index === 0 ? 'first' : 'other';
                    const requestId = 'core4-search-' + name;
                    const output = controls.querySelector('#search-' + name + '-result');
                    controls.querySelector('#search-' + name).addEventListener('click', event => {
                        if (!event.isTrusted) throw new Error('Search requires trusted input');
                        output.textContent = 'Searching';
                        void capability.run(ref, 'Ara(bic)', {requestId, useRegex: true}).then(result => {
                            output.textContent = result.results.map(hit => hit.excerpt.match).join(' | ') || 'No results';
                        }, error => { output.textContent = error.message; });
                    });
                });
                controls.querySelector('#search-cancel-first').addEventListener('click', event => {
                    if (!event.isTrusted) throw new Error('Cancel requires trusted input');
                    void capability.cancel('core4-search-first');
                });
            })()`);
            await page.route(
                (url) => url.pathname.includes('browserSearch.worker'),
                async (route) => {
                    await releaseWorker.promise;
                    await route.continue().catch(() => undefined);
                },
            );
            await page.locator('#search-first').click();
            await page.locator('#search-other').click();
            await page.waitForFunction(() => Reflect.get(window, '__searchPosted') === 2);
            await page.locator('#search-cancel-first').click();
            releaseWorker.resolve(undefined);
            await expect.poll(() => page.locator('#search-other-result').textContent(), {timeout: 30_000}).toContain('Arabic');
        } finally {
            releaseWorker.resolve(undefined);
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);

    it('preserves the regex budget across normalization at the page-text cap', async () => {
        try {
            const page = await lifecycle.browser.newPage();
            const url = `${lifecycle.origin}/__search-normalization`;
            await page.route(url, (route) =>
                route.fulfill({
                    contentType: 'text/html',
                    body: '<!doctype html><html><body>Search normalization</body></html>',
                }),
            );
            await page.goto(url, {waitUntil: 'domcontentloaded'});
            const results = await page.evaluate<
                Array<{
                    size: number;
                    remainingMs: number;
                    nextMatches?: number;
                    error?: string;
                }>
            >(`(async () => {
                const {matchBrowserSearchPageWindow: match} = await import('/_nuxt/platform/browser-api/matchBrowserSearchPageWindow.ts');
                const options = {useRegex: true, matchCase: false, wholeWord: false};
                const results = [];
                for (const size of [1000000, 8388608]) {
                    const budget = {remainingMs: 250};
                    const started = performance.now();
                    try {
                        await match('a'.repeat(size), '^Z', options, 501, 0, budget, new AbortController().signal);
                        const next = await match('Z', '^Z', options, 501, 0, budget, new AbortController().signal);
                        results.push({size, elapsedMs: Math.round(performance.now() - started), remainingMs: budget.remainingMs, nextMatches: next.matches.length});
                    } catch (error) {
                        results.push({size, remainingMs: budget.remainingMs, error: String(error)});
                    }
                }
                return results;
            })()`);
            console.info('Normalization budget', JSON.stringify(results));
            expect(results.every((result) => !result.error && result.remainingMs > 0 && result.nextMatches === 1)).toBe(true);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 90_000);

    it.each([
        {
            label: 'literal without workers',
            fragmented: false,
        },
        {
            label: 'later fragmented window',
            fragmented: true,
        },
    ])(
        'reconciles search highlight text: $label',
        async ({fragmented}) => {
            const evidenceDir = resolve(process.cwd(), `.devkit/search-highlight-regressions/${process.pid}`);
            mkdirSync(evidenceDir, {recursive: true});
            try {
                const page = await lifecycle.browser.newPage();
                const url = `${lifecycle.origin}/__highlight-window`;
                await page.route(url, (route) =>
                    route.fulfill({
                        contentType: 'text/html',
                        body: '<!doctype html><html><body><button id="highlight">Highlight selected result</button><div class="pdfViewer"><div id="ink"></div><div id="layer" class="textLayer"></div></div></body></html>',
                    }),
                );
                await page.goto(url, {waitUntil: 'domcontentloaded'});
                await page.evaluate(`Promise.all([
                import('/_nuxt/assets/css/main.css'),
                import('/_nuxt/assets/css/pdf-search-highlights.scss'),
            ]).then(() => undefined)`);
                await page.addStyleTag({
                    content:
                        'body {font: 24px sans-serif} .pdfViewer {position: relative} #ink, #layer {white-space: pre} #layer {position: absolute; inset: 0; color: transparent}',
                });
                await page.evaluate(`(async () => {
                const {usePdfSearchHighlight} = await import('/_nuxt/modules/pdf-viewer/runtime/composables/usePdfSearchHighlight.ts');
                const {registerTextLayerTextMapping} = await import('/_nuxt/modules/pdf-viewer/engine/search/pdfSearchHighlightDom.ts');
                const fragmented = ${fragmented};
                const items = fragmented ? ['needle', '\\n', ...'needle'] : ['prefix needle'];
                const layer = document.querySelector('#layer');
                document.querySelector('#ink').textContent = items.join('');
                const spans = items.map(text => {
                    const span = document.createElement('span');
                    span.textContent = text;
                    layer.append(span);
                    return span;
                });
                registerTextLayerTextMapping(layer, {textDivs: spans, textContentItemsStr: items});
                if (!fragmented) window.Worker = undefined;
                const highlight = usePdfSearchHighlight();
                document.querySelector('#highlight').addEventListener('click', event => {
                    if (!event.isTrusted) throw new Error('Highlight requires trusted input');
                    const start = fragmented ? 7 : 0;
                    const ordinal = fragmented ? 1 : 0;
                    highlight.highlightPage(layer, {
                        pageIndex: 0, pageText: '', searchQuery: 'needle',
                        searchOptions: {useRegex: fragmented, matchCase: false, wholeWord: false},
                        matches: [{start, end: start + 6, matchIndex: ordinal, pageMatchIndex: ordinal}],
                    }, {pageIndex: 0, startOffset: start, endOffset: start + 6, matchIndex: ordinal, pageMatchIndex: ordinal});
                });
            })()`);
                await page.locator('#highlight').click();
                try {
                    await expect
                        .poll(async () => (await page.locator('.pdf-search-highlight--current').allTextContents()).join(''))
                        .toBe('needle');
                    expect(await page.locator('#layer').textContent()).toBe(fragmented ? 'needle\nneedle' : 'prefix needle');
                    const paint = await page
                        .locator('.pdf-search-highlight--current')
                        .first()
                        .evaluate((element) => ({
                            background: getComputedStyle(element).backgroundColor,
                            width: element.getBoundingClientRect().width,
                        }));
                    expect(paint.background).not.toBe('rgba(0, 0, 0, 0)');
                    expect(paint.width).toBeGreaterThan(0);
                    if (fragmented) {
                        expect(await page.locator('#layer > span').first().locator('.pdf-search-highlight').count()).toBe(0);
                    }
                } finally {
                    const label = fragmented ? 'fragmented' : 'literal';
                    await page.screenshot({path: resolve(evidenceDir, `${label}.png`)});
                    writeFileSync(
                        resolve(evidenceDir, `${label}.json`),
                        JSON.stringify(
                            {
                                current: (await page.locator('.pdf-search-highlight--current').allTextContents()).join(''),
                                text: await page.locator('#layer').textContent(),
                            },
                            null,
                            2,
                        ),
                    );
                }
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        },
        90_000,
    );

    it.each([true, false])(
        'paints authoritative regex highlights while trusted input stays responsive (known text: %s)',
        async (knownText) => {
            try {
                // The blank renderer fixture loads product CSS directly.
                const page = await lifecycle.browser.newPage({bypassCSP: true});
                const url = `${lifecycle.origin}/__highlight-responsiveness`;
                await page.route(url, (route) =>
                    route.fulfill({
                        contentType: 'text/html',
                        body: '<!doctype html><html><body><button id="highlight">Highlight</button><button id="respond">Respond</button><output id="response">Ready</output><div class="pdfViewer"><div id="page-ink"></div><div id="text-layer" class="textLayer"></div></div></body></html>',
                    }),
                );
                await page.goto(url, {waitUntil: 'domcontentloaded'});
                await page.evaluate(`Promise.all([
                import('/_nuxt/assets/css/main.css'),
                import('/_nuxt/assets/css/pdf-search-highlights.scss'),
            ]).then(() => undefined)`);
                await page.addStyleTag({
                    content: '.pdfViewer {position: relative} .textLayer {position: absolute; inset: 0; color: transparent}',
                });
                await page.evaluate(`(async () => {
                const {usePdfSearchHighlight} = await import('/_nuxt/modules/pdf-viewer/runtime/composables/usePdfSearchHighlight.ts');
                const {registerTextLayerTextMapping} = await import('/_nuxt/modules/pdf-viewer/engine/search/pdfSearchHighlightDom.ts');
                const layer = document.querySelector('#text-layer');
                const span = document.createElement('span');
                const text = 'needle ' + 'a'.repeat(250000) + '!';
                document.querySelector('#page-ink').textContent = text;
                span.textContent = text;
                layer.append(span);
                registerTextLayerTextMapping(layer, {textDivs: [span], textContentItemsStr: [text]});
                const highlight = usePdfSearchHighlight();
                document.querySelector('#highlight').addEventListener('click', event => {
                    if (!event.isTrusted) throw new Error('Highlight requires trusted input');
                    highlight.highlightPage(layer, {
                        pageIndex: 0, pageText: ${knownText ? 'text' : "''"}, searchQuery: 'needle|a+.a+$',
                        searchOptions: {useRegex: true, matchCase: false, wholeWord: false},
                        matches: [{start: 0, end: 6, matchIndex: 0, pageMatchIndex: 0}],
                    }, null);
                });
                document.querySelector('#respond').addEventListener('click', event => {
                    if (!event.isTrusted) throw new Error('Response requires trusted input');
                    document.querySelector('#response').textContent = 'Responded';
                });
            })()`);
                // Containment also bounds the pre-fix renderer when its click handler
                // runs the pathological failure tail after the valid needle match.
                let containment: ReturnType<typeof setTimeout> | undefined;
                const action = (async () => {
                    const started = performance.now();
                    await page.locator('#highlight').click();
                    await page.locator('#respond').click();
                    await expect.poll(() => page.locator('#response').textContent(), {timeout: 1_000}).toBe('Responded');
                    const acknowledgementMs = performance.now() - started;
                    expect(acknowledgementMs).toBeLessThan(1_000);
                    // A failed match cannot verify backend coordinates in unknown layer text.
                    await expect.poll(() => page.locator('.pdf-search-highlight').allTextContents()).toEqual(knownText ? ['needle'] : []);
                    if (knownText) {
                        const painted = await page.locator('.pdf-search-highlight').evaluate((element) => ({
                            background: getComputedStyle(element).backgroundColor,
                            width: element.getBoundingClientRect().width,
                        }));
                        expect(painted.background).not.toBe('rgba(0, 0, 0, 0)');
                        expect(painted.width).toBeGreaterThan(0);
                    }
                    console.info('Highlight trusted click acknowledgement', acknowledgementMs);
                })();
                try {
                    await Promise.race([
                        action,
                        new Promise<never>((_resolve, reject) => {
                            containment = setTimeout(
                                () => reject(new Error('Renderer highlight blocked trusted input for 3 seconds')),
                                3_000,
                            );
                        }),
                    ]);
                } finally {
                    clearTimeout(containment);
                }
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        },
        90_000,
    );

    it('finishes a backtracking-hostile DjVu regex in linear time via WASM and keeps the page responsive', async () => {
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
            await (await chooserPromise).setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/search/regex-budget-text-layer.djvu'));
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor({
                state: 'visible',
                timeout: 90_000,
            });
            await page.evaluate(async () => {
                const testApi = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                if (!(await testApi?.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('DjVu viewer open did not settle');
                }
            });

            const regexToggle = page.locator('.document-search-bar button[aria-label="Use regular expression"]:visible');
            if ((await regexToggle.count()) === 0) {
                if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
                    await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
                }
                await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
            }
            await regexToggle.first().click();
            const searchInput = page.locator('.document-search-bar input:visible').first();
            await searchInput.fill('a+.a+$');
            await searchInput.press('Enter');

            // Backtracking engines take quadratic time on a+.a+$ over this run of a's;
            // evb-pdf-search.wasm's linear-time automaton finishes cleanly without
            // stalling the worker or blocking page input.
            await expect
                .poll(() => page.locator('.document-search-results:visible').first().textContent(), {timeout: 10_000})
                .toMatch(/No results found/u);
            await regexToggle.first().click();
            await expect.poll(() => regexToggle.first().getAttribute('aria-pressed'), {timeout: 1_000}).toBe('false');
            expect(consoleProblems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 180_000);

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

            const searchInput = page.locator('.document-search-bar input:visible').first();
            if ((await searchInput.count()) === 0) {
                if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
                    await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
                }
                await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
            }
            await searchInput.fill('fox');
            await searchInput.press('Enter');
            await page.locator('.document-search-result:visible').first().click({timeout: 30_000});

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
                    {timeout: 30_000},
                )
                .toEqual({
                    summary: expect.stringMatching(/^5 results\b/u),
                    boxRows: 5,
                });
            expect(consoleProblems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);

    it('finds a query of the full permitted length on the last page of a long document', async () => {
        // Desktop admits any query up to the shared length limit on any
        // document. The browser once refused query length × pages > 8,000,000.
        const pageCount = 4_001;
        const query = Array.from({length: 400}, (_, index) => `word${index}`)
            .join(' ')
            .slice(0, 2_000)
            .trim();
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let pageNumber = 1; pageNumber < pageCount; pageNumber += 1) {
            pdf.addPage([612, 792]).drawText(`Filler page ${pageNumber}`, {
                font,
                size: 12,
                x: 72,
                y: 720,
            });
        }
        pdf.addPage([9_000, 792]).drawText(query, {
            font,
            size: 8,
            x: 36,
            y: 720,
        });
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
            await (
                await chooserPromise
            ).setFiles({
                name: 'long-query.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 60_000,
            });

            const searchInput = page.locator('.document-search-bar input:visible').first();
            if ((await searchInput.count()) === 0) {
                if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
                    await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
                }
                await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
            }
            await searchInput.fill(query);
            await searchInput.press('Enter');

            const resultsText = () => page.locator('.document-search-results:visible').first().textContent();
            await expect.poll(resultsText, {timeout: 180_000}).toMatch(/\b1 result\b|unavailable|failed|error|exceeds/iu);
            expect(await resultsText()).toMatch(/\b1 result\b/u);
            expect(await page.locator('.document-search-result:visible .document-search-result-highlight').first().textContent()).toMatch(
                /^word0 word1 word2/u,
            );
            expect(consoleProblems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 300_000);
});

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
    it('keeps rotated search boxes on their words without coordinate warnings', async () => {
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
        const evidenceDir = resolve(process.cwd(), `.devkit/lane-a-1094/browser-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
        writeFileSync(resolve(evidenceDir, 'source.pdf'), bytes);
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
        } finally {
            try {
                if (page) {
                    await page.screenshot({path: resolve(evidenceDir, 'final.png')}).catch(() => {});
                    await page.close();
                }
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        }
    }, 120_000);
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
it('finds words in an invisible text layer placed glyph by glyph', async () => {
    try {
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

        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        const consoleProblems = collectConsoleProblems(page);
        await openPdfFromChooser(page, {
            name: 'glyph-placed-ocr-layer.pdf',
            mimeType: 'application/pdf',
            buffer: Buffer.from(await fixture.save()),
        });
        await page.locator('.page_container--rendered canvas').first().waitFor({
            state: 'visible',
            timeout: 30_000,
        });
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
            .poll(() => page.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
            .toMatch(/1 result/u);
        expect(await page.locator('.document-search-result:visible .document-search-result-highlight').allTextContents()).toEqual([
            'Recognized scan',
        ]);
        await searchInput.first().fill('Recognizedscan');
        await searchInput.first().press('Enter');
        await expect
            .poll(() => page.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
            .toMatch(/No results found/u);
        expect(consoleProblems).toEqual([]);
    } finally {
        await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
    }
}, 120_000);

// Browser OCR end to end: the pinned English model downloads from GitHub, the
// WebAssembly Tesseract reads the page and the searchable layer is written
// into the document, so the app's own search finds what it recognized.
it('recognizes a scanned page with browser OCR so search finds its words', async () => {
    try {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        const consoleProblems = collectConsoleProblems(page);
        await openPdfFromChooser(page, resolve(process.cwd(), 'tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf'));
        await page.locator('.page_container--rendered canvas').first().waitFor({
            state: 'visible',
            timeout: 30_000,
        });
        const searchInput = page.locator('.document-search-bar input:visible').first();
        const searchFor = async (term: string) => {
            if ((await searchInput.count()) === 0) {
                if ((await page.locator('[data-testid="document-sidebar"]:visible').count()) === 0) {
                    await page.locator('button[aria-label="Toggle Sidebar"]:visible').first().click();
                }
                await page.locator('[data-testid="document-sidebar"] [role="tab"]:visible', {hasText: 'Search'}).first().click();
            }
            await searchInput.fill(term);
            await searchInput.press('Enter');
        };
        await searchFor('survive');
        await expect
            .poll(() => page.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
            .toMatch(/No results/u);

        const toolbar = page.locator('.editor-global-toolbar-shell');
        const ocrButton = toolbar.getByRole('button', {
            name: 'OCR',
            exact: true,
        });
        if (await ocrButton.isVisible()) {
            await ocrButton.click();
        } else {
            await toolbar.getByRole('button', {name: 'More tools'}).first().click();
            await page
                .getByRole('menuitem', {
                    name: 'OCR',
                    exact: true,
                })
                .click();
        }
        const dialog = page.getByRole('dialog');
        await dialog
            .getByText(/^Current page/u)
            .first()
            .click();
        await dialog
            .getByRole('button', {name: /start OCR/u})
            .first()
            .click();
        await dialog.getByText('OCR complete').first().waitFor({timeout: 120_000});
        await dialog
            .getByRole('button', {
                name: 'Close',
                exact: true,
            })
            .first()
            .click();

        // The same query again would step to its next result; start a new search.
        await searchInput.fill('');
        await searchFor('survive');
        await expect
            .poll(
                async () =>
                    Number(
                        /(\d+) results?/u.exec((await page.locator('.document-search-results:visible').first().textContent()) ?? '')?.[1] ??
                            0,
                    ),
                {timeout: 30_000},
            )
            .toBeGreaterThanOrEqual(20);
        expect(consoleProblems).toEqual([]);
    } finally {
        await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
    }
}, 240_000);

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

describe('P2-08 browser canonical visible-search parity (D13, D14, D15)', () => {
    it('returns 0 hits for forms.pdf widget appearances and matches desktop S2 excerpts, offsets, counts, and highlights', async () => {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1280,
                height: 900,
            },
        });
        const consoleProblems = collectConsoleProblems(page);
        try {
            await page.addInitScript(() => {
                localStorage.setItem('pdfHighlightMode', 'dom');
            });

            // 1. D14: forms.pdf widget appearances (`VISIBLE`, `REMOVED-SECRET`) must return 0 hits.
            await openPdfFromChooser(page, {
                name: 'forms.pdf',
                mimeType: 'application/pdf',
                buffer: readFileSync(resolve(process.cwd(), 'tests/fixtures/electron/pdf-preservation/forms.pdf')),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({state: 'visible', timeout: 30_000});
            const searchTab = page.getByRole('tab', {name: 'Search', exact: true});
            if (!(await searchTab.isVisible())) {
                await page.getByRole('button', {name: 'Toggle Sidebar', exact: true}).click();
            }
            await searchTab.click();
            const searchInput = page.locator('.document-search-bar input:visible').first();
            for (const query of ['VISIBLE', 'REMOVED-SECRET']) {
                await searchInput.fill(query);
                await searchInput.press('Enter');
                await expect
                    .poll(() => page.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
                    .toContain('No results found');
                expect(await page.locator('.document-search-result:visible').count()).toBe(0);
            }

            // 2. D15: S2 crop boundary fixture matches desktop reference offsets, excerpts, counts, and highlight rectangles (including fractional-edge `X`).
            const s2Buffer = readFileSync(resolve(process.cwd(), 'tests/fixtures/pdf-text/s2-crop-boundary.pdf'));
            const pdfjsLegacy = await import('pdfjs-dist/legacy/build/pdf.mjs');
            const {createPdfjsNodeDocumentOptions} = await import('@electron/features/search/pdfjsPageTexts');
            const {readPdfjsPageText} = await import('@pdf-core/pdfjsPageText');
            const {findPdfSearchMatches} = await import('@pdf-core/pdfSearchAlgorithms');
            const {buildPdfSearchExcerpt} = await import('@pdf-core/pdfSearchCore');
            const {createSearchPageWordIndex, collectSearchMatchWordsFromIndex} = await import('@pdf-core/collectSearchMatchWords');
            const {extractPdfjsWordBoxesFromOperatorList, getPdfjsPageViewBox} = await import('@pdf-core/pdfjsTextGeometry');
            const {SEARCH_EXCERPT_CONTEXT_CHARS} = await import('@contracts/search');

            interface IDesktopS2Reference {
                query: 'INSIDE_100' | 'X' | 'VISIBLE_275';
                pageNumber: 1 | 2;
                startOffset: number;
                endOffset: number;
                excerpt: {
                    prefix: boolean;
                    suffix: boolean;
                    before: string;
                    match: string;
                    after: string;
                };
                pageWidth: number;
                pageHeight: number;
                normalizedBox: {
                    x: number;
                    y: number;
                    width: number;
                    height: number;
                };
                attachedWords?: ReadonlyArray<{text: string; x: number; y: number; width: number; height: number}>;
            }

            const desktopReferences: IDesktopS2Reference[] = [];
            const desktopTask = pdfjsLegacy.getDocument({
                data: new Uint8Array(s2Buffer),
                ...createPdfjsNodeDocumentOptions(),
            });
            try {
                const desktopDoc = await desktopTask.promise;
                for (const [query, pageNumber] of [
                    ['INSIDE_100', 1],
                    ['X', 1],
                    ['VISIBLE_275', 2],
                ] as const) {
                    const desktopPage = await desktopDoc.getPage(pageNumber);
                    const desktopData = await readPdfjsPageText(desktopPage as unknown as Parameters<typeof readPdfjsPageText>[0], {
                        purpose: 'visible-search',
                        ops: pdfjsLegacy.OPS,
                    });
                    expect(desktopData.status).toBe('available');
                    if (desktopData.status !== 'available') {
                        throw new Error(desktopData.message);
                    }
                    const matches = findPdfSearchMatches(desktopData.text, query);
                    expect(matches).toHaveLength(1);
                    const match = matches[0]!;
                    const excerpt = buildPdfSearchExcerpt(
                        desktopData.text,
                        match.startOffset,
                        match.endOffset,
                        SEARCH_EXCERPT_CONTEXT_CHARS,
                    );
                    const wordIndex = createSearchPageWordIndex(desktopData);
                    const attachedWords = wordIndex
                        ? collectSearchMatchWordsFromIndex(wordIndex, match.startOffset, match.endOffset)
                        : undefined;
                    const pageBox = getPdfjsPageViewBox(desktopPage);
                    const operatorList = await desktopPage.getOperatorList();
                    const allOperatorWords = extractPdfjsWordBoxesFromOperatorList(operatorList, pageBox, pdfjsLegacy.OPS);
                    const refWord = attachedWords?.[0] ?? allOperatorWords.find((word) => word.text === query);
                    expect(refWord).toBeDefined();
                    desktopReferences.push({
                        query,
                        pageNumber,
                        startOffset: match.startOffset,
                        endOffset: match.endOffset,
                        excerpt,
                        pageWidth: pageBox.pageWidth,
                        pageHeight: pageBox.pageHeight,
                        normalizedBox: {
                            x: refWord!.x / pageBox.pageWidth,
                            y: refWord!.y / pageBox.pageHeight,
                            width: refWord!.width / pageBox.pageWidth,
                            height: refWord!.height / pageBox.pageHeight,
                        },
                        ...(attachedWords === undefined ? {} : {attachedWords}),
                    });
                    desktopPage.cleanup();
                }
            } finally {
                await desktopTask.destroy();
            }

            // Sanity-check the desktop fixture reference values including fractional-edge `X` on page 1.
            expect(desktopReferences.map((ref) => [ref.query, ref.pageNumber, ref.startOffset, ref.endOffset])).toEqual([
                ['INSIDE_100', 1, 0, 10],
                ['X', 1, 11, 12],
                ['VISIBLE_275', 2, 2, 13],
            ]);

            const s2Page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1280,
                    height: 900,
                },
            });
            try {
                await s2Page.addInitScript(() => {
                    localStorage.setItem('pdfHighlightMode', 'dom');
                });
                await openPdfFromChooser(s2Page, {
                    name: 's2-crop-boundary.pdf',
                    mimeType: 'application/pdf',
                    buffer: s2Buffer,
                });
                await s2Page.locator('.page_container--rendered canvas').first().waitFor({state: 'visible', timeout: 30_000});

                // 2a. Verify browser search capability results match desktop offsets, excerpts, and word geometry verbatim.
                const browserCapabilityResults = (await s2Page.evaluate(`(async () => {
                    const {browserDocumentStore} = await import('/_nuxt/platform/browserDocumentStore.ts');
                    const {createBrowserSearchCapability} = await import('/_nuxt/platform/browser-api/createBrowserSearchCapability.ts');
                    const bytes = new Uint8Array(${JSON.stringify([...s2Buffer])});
                    const ref = await browserDocumentStore.createStoredDocument('s2-crop-boundary-parity.pdf', bytes, {
                        mimeType: 'application/pdf',
                        kind: 'source',
                        retention: 'transient',
                        saveKind: 'pdf',
                    });
                    const {capability, clearSearchCaches} = createBrowserSearchCapability();
                    try {
                        const out = {};
                        for (const query of ['INSIDE_100', 'X', 'VISIBLE_275', 'OUTSIDE_100', 'LEFT']) {
                            out[query] = await capability.run(ref, query);
                        }
                        return out;
                    } finally {
                        await clearSearchCaches(ref);
                    }
                })()`)) as Record<string, unknown>;

                for (const absent of ['OUTSIDE_100', 'LEFT'] as const) {
                    expect(browserCapabilityResults[absent]).toEqual({results: [], truncated: false});
                }
                for (const ref of desktopReferences) {
                    const response = browserCapabilityResults[ref.query] as {
                        results: Array<{
                            pageNumber: number;
                            startOffset: number;
                            endOffset: number;
                            excerpt: IDesktopS2Reference['excerpt'];
                            pageWidth?: number;
                            pageHeight?: number;
                            words?: ReadonlyArray<{text: string; x: number; y: number; width: number; height: number}>;
                        }>;
                        truncated: boolean;
                    };
                    expect(response.truncated).toBe(false);
                    expect(response.results).toHaveLength(1);
                    const hit = response.results[0]!;
                    expect(hit.pageNumber).toBe(ref.pageNumber);
                    expect(hit.startOffset).toBe(ref.startOffset);
                    expect(hit.endOffset).toBe(ref.endOffset);
                    expect(hit.excerpt).toEqual(ref.excerpt);
                    if (ref.attachedWords !== undefined) {
                        expect(hit.pageWidth).toBeCloseTo(ref.pageWidth, 3);
                        expect(hit.pageHeight).toBeCloseTo(ref.pageHeight, 3);
                        expect(hit.words).toHaveLength(ref.attachedWords.length);
                        for (let wordIndex = 0; wordIndex < ref.attachedWords.length; wordIndex += 1) {
                            const actualWord = hit.words![wordIndex]!;
                            const expectedWord = ref.attachedWords[wordIndex]!;
                            expect(actualWord.text).toBe(expectedWord.text);
                            expect(actualWord.x).toBeCloseTo(expectedWord.x, 2);
                            expect(actualWord.y).toBeCloseTo(expectedWord.y, 2);
                            expect(actualWord.width).toBeCloseTo(expectedWord.width, 2);
                            expect(actualWord.height).toBeCloseTo(expectedWord.height, 2);
                        }
                    }
                }

                // 2b. Verify real UI search results, rendered excerpts, and painted highlight bounding rectangles match desktop reference.
                const s2SearchTab = s2Page.getByRole('tab', {name: 'Search', exact: true});
                if (!(await s2SearchTab.isVisible())) {
                    await s2Page.getByRole('button', {name: 'Toggle Sidebar', exact: true}).click();
                }
                await s2SearchTab.click();
                const s2Input = s2Page.locator('.document-search-bar input:visible').first();
                for (const absent of ['OUTSIDE_100', 'LEFT']) {
                    await s2Input.fill(absent);
                    await s2Input.press('Enter');
                    await expect
                        .poll(() => s2Page.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
                        .toContain('No results found');
                }
                for (const ref of desktopReferences) {
                    await s2Input.fill(ref.query);
                    await s2Input.press('Enter');
                    await expect.poll(() => s2Page.locator('.document-search-result:visible').count(), {timeout: 30_000}).toBe(1);
                    const resultItem = s2Page.locator('.document-search-result:visible').first();
                    const expectedSnippet = `${ref.excerpt.before}${ref.excerpt.match}${ref.excerpt.after}`.replace(/\s+/gu, ' ').trim();
                    const renderedSnippet = ((await resultItem.textContent()) ?? '').replace(/\s+/gu, ' ').trim();
                    expect(renderedSnippet).toBe(`Match 1${expectedSnippet}`);
                    expect(await resultItem.locator('.document-search-result-highlight').allTextContents()).toEqual([ref.excerpt.match]);

                    await resultItem.click();
                    const pageCanvas = s2Page.locator(`.page_container[data-page="${ref.pageNumber}"] canvas`).first();
                    await pageCanvas.waitFor({state: 'visible', timeout: 15_000});
                    const highlight = s2Page.locator(
                        `.page_container[data-page="${ref.pageNumber}"] .pdf-word-box--current, .page_container[data-page="${ref.pageNumber}"] .pdf-search-highlight--current`,
                    );
                    await expect.poll(() => highlight.count(), {timeout: 15_000}).toBeGreaterThan(0);
                    const [box, canvasBox] = await Promise.all([highlight.first().boundingBox(), pageCanvas.boundingBox()]);
                    expect(box).not.toBeNull();
                    expect(canvasBox).not.toBeNull();
                    expect(box!.width).toBeGreaterThan(0);
                    expect(box!.height).toBeGreaterThan(0);

                    const actualNorm = {
                        x: (box!.x - canvasBox!.x) / canvasBox!.width,
                        y: (box!.y - canvasBox!.y) / canvasBox!.height,
                        width: box!.width / canvasBox!.width,
                        height: box!.height / canvasBox!.height,
                    };
                    expect(Math.abs(actualNorm.x - ref.normalizedBox.x)).toBeLessThan(0.04);
                    expect(Math.abs(actualNorm.y - ref.normalizedBox.y)).toBeLessThan(0.04);
                    expect(Math.abs(actualNorm.width - ref.normalizedBox.width)).toBeLessThan(0.06);
                    expect(Math.abs(actualNorm.height - ref.normalizedBox.height)).toBeLessThan(0.06);
                }
            } finally {
                await s2Page.close();
            }

            expect(consoleProblems).toEqual([]);
        } finally {
            await page.close();
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });
});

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
