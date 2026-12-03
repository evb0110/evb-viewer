import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {PDFDocument, StandardFonts} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import {
    lifecycle,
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
