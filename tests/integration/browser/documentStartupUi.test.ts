import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument, PDFName, PDFString, StandardFonts } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    openPdfFromChooser,
    addNote,
    noteTexts,
    settleActiveOpen,
    waitForAnimationFrames,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it('keeps the pinned Rust PDF engines and unsaved work when a deployment changes in an open tab', async () => {
        const evidenceDir = resolve(process.cwd(), '.devkit/browser-pdf-deployment');
        mkdirSync(evidenceDir, { recursive: true });
        const reader = browserWasmPath('evb-pdf-page-ops.wasm');
        const tile = browserWasmPath('evb-pdf-tile.wasm');
        for (const path of [reader, tile]) {
            expect(path).toMatch(/^\/wasm\/by-content\/[a-f0-9]{64}\//u);
        }
        const requests: Array<{
            path: string;
            afterDeployment: boolean;
        }> = [];
        let deployed = false;
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_200,
                height: 900,
            },
        });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        const active = page.locator('.workspace-host[data-workspace-active="true"]');
        try {
            // Old immutable cohorts remain available across deploys. Simulate a new
            // deployment replacing both mutable paths with incompatible bytes.
            await page.context().route(
                ({ pathname }) => /^\/pdf(?:js)?\//u.test(pathname) || /\/evb-pdf-(?:page-ops|tile)\.wasm$/u.test(pathname),
                async (route) => {
                    const path = new URL(route.request().url()).pathname;
                    requests.push({ path, afterDeployment: deployed });
                    if (/^\/pdf(?:js)?\//u.test(path)) {
                        await route.abort();
                    } else if (deployed && path !== reader && path !== tile) {
                        await route.fulfill({ contentType: 'application/wasm', body: 'new deployment' });
                    } else {
                        await route.continue();
                    }
                },
            );
            const makePdf = async (label: string, knockout = false) => {
                const pdf = await PDFDocument.create();
                const source = pdf.addPage([400, 600]);
                if (knockout) {
                    // A knockout group needs the separate, lazily loaded tile engine.
                    source.node.set(PDFName.of('Group'), pdf.context.obj({ S: 'Transparency', K: true }));
                }
                source.drawText(label, {
                    x: 40,
                    y: 540,
                });
                return {
                    name: `${label}.pdf`,
                    mimeType: 'application/pdf',
                    buffer: Buffer.from(await pdf.save()),
                };
            };
            await openPdfFromChooser(page, await makePdf('Before deployment'));
            await expect.poll(() => active.locator('.textLayer').first().textContent()).toContain('Before deployment');
            await settleActiveOpen(page);
            await addNote(page, 'Unsaved across deployment', {
                x: 100,
                y: 150,
            });
            const firstTab = page.getByRole('tab').filter({ hasText: 'Before deployment.pdf' });
            await expect.poll(() => firstTab.getAttribute('class')).toContain('is-dirty');
            const documentToken = await page.evaluate(() => {
                const token = crypto.randomUUID();
                Reflect.set(window, '__pdfDeploymentDocument', token);
                return token;
            });
            // A second renderer loads the same release before the switch, but has no
            // tile worker yet. The edited tab can already have a warm module.
            const coldPage = await context.newPage();
            await coldPage.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await coldPage.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(coldPage);
            keepFileChooserInterceptionEnabled(coldPage);
            deployed = true;
            const coldChooser = coldPage.waitForEvent('filechooser');
            await coldPage.getByRole('button', { name: 'Open File', exact: true }).first().click();
            await (await coldChooser).setFiles(await makePdf('Cold tile', true));
            await coldPage.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });
            await expect.poll(() => coldPage.locator('.textLayer').first().textContent()).toContain('Cold tile');
            await coldPage.close();
            await page
                .getByRole('button', {
                    name: 'New Tab',
                    exact: true,
                })
                .click();
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (await chooser).setFiles(await makePdf('After deployment', true));
            await expect.poll(() => active.locator('.textLayer').first().textContent()).toContain('After deployment');
            await active.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });
            await settleActiveOpen(page);
            expect(requests).toContainEqual({ path: reader, afterDeployment: false });
            expect(requests).toContainEqual({ path: tile, afterDeployment: true });
            expect(new Set(requests.map(({ path }) => path))).toEqual(new Set([reader, tile]));
            expect(await page.evaluate(() => Reflect.get(window, '__pdfDeploymentDocument'))).toBe(documentToken);
            await firstTab.click();
            await expect.poll(() => active.locator('.textLayer').first().textContent()).toContain('Before deployment');
            await active.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });
            expect(await firstTab.getAttribute('class')).toContain('is-dirty');
            const download = page.waitForEvent('download');
            await page.locator('.save-split-primary:visible').first().click();
            const savedPath = resolve(evidenceDir, 'preserved.pdf');
            await (await download).saveAs(savedPath);
            expect(noteTexts(await PDFDocument.load(readFileSync(savedPath)))).toContain('Unsaved across deployment');
            await page.screenshot({ path: resolve(evidenceDir, 'preserved.png') });
            expect(problems).toEqual([]);
        } finally {
            writeFileSync(resolve(evidenceDir, 'requests.json'), JSON.stringify(requests, null, 2));
            writeFileSync(resolve(evidenceDir, 'console.json'), JSON.stringify(problems, null, 2));
            await page.context().close();
        }

        // The renderer and page-ops worker must run without built-ins newer
        // than Chrome 128 or than Firefox 115 ESR, the last Firefox for
        // Windows 7, 8 and 8.1. The app installs fallbacks for the latter.
        {
            const missingApisScript = `(() => {
            const targets = [
                [Promise, 'withResolvers'],
                [AbortSignal, 'any'],
                [Map, 'groupBy'],
                [Intl, 'Segmenter'],
                [Uint8Array.prototype, 'toHex'],
                [Uint8Array.prototype, 'toBase64'],
                [Uint8Array, 'fromBase64'],
                [Map.prototype, 'getOrInsertComputed'],
                [Map.prototype, 'getOrInsert'],
                [WeakMap.prototype, 'getOrInsertComputed'],
                [WeakMap.prototype, 'getOrInsert'],
                [Math, 'sumPrecise'],
                [RegExp, 'escape'],
            ];
            for (const [target, key] of targets) {
                if (key in target && !Reflect.deleteProperty(target, key)) {
                    throw new Error('Failed to remove a built-in newer than the supported browsers: ' + String(key));
                }
            }
        })();`;
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            const consoleProblems = collectConsoleProblems(page);
            const interceptedWorkers: string[] = [];
            const originalWorkerParam = 'evb-original-worker';
            const workerMissingApisPath = '/__evb-test-missing-builtins.mjs';
            try {
                // Imports evaluate in order and before a module's own body, so
                // the page-ops worker is replaced by a module that first imports
                // the removal, then the real worker. No top-level await delays
                // the worker's message handlers.
                await page.context().route(
                    (url) => url.pathname === workerMissingApisPath,
                    (route) =>
                        route.fulfill({
                            status: 200,
                            contentType: 'text/javascript; charset=utf-8',
                            body: `if (typeof DedicatedWorkerGlobalScope === 'undefined' || !(self instanceof DedicatedWorkerGlobalScope)) { throw new Error('Expected PDF page worker to run in a DedicatedWorkerGlobalScope'); }\n${missingApisScript}`,
                        }),
                );
                await page.context().route(
                    (url) =>
                        /\/browserPageOps\.worker(?:-[\w-]+)?\.(?:ts|js|mjs)$/u.test(url.pathname) &&
                        !url.searchParams.has(originalWorkerParam),
                    async (route) => {
                        const workerUrl = new URL(route.request().url());
                        interceptedWorkers.push(workerUrl.pathname);
                        const response = await route.fetch();
                        const headers = { ...response.headers() };
                        delete headers['content-length'];
                        delete headers['content-encoding'];
                        workerUrl.searchParams.set(originalWorkerParam, '1');
                        await route.fulfill({
                            status: response.status(),
                            headers,
                            contentType: 'text/javascript; charset=utf-8',
                            body: `import ${JSON.stringify(workerMissingApisPath)};\nimport ${JSON.stringify(workerUrl.href)};`,
                        });
                    },
                );
                await page.addInitScript(missingApisScript);
                await openPdfFromChooser(page, resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'));
                const active = page.locator('.workspace-host[data-workspace-active="true"]');
                await settleActiveOpen(page);
                await expect.poll(() => active.locator('.textLayer').first().textContent()).toContain('Hello Arabic world');
                await page.waitForFunction(() => {
                    const canvas = document.querySelector<HTMLCanvasElement>(
                        '.workspace-host[data-workspace-active="true"] .page_container[data-page="1"][data-page-raster="current"] canvas',
                    );
                    const context = canvas?.getContext('2d');
                    if (!canvas || !context || canvas.width === 0 || canvas.height === 0) {
                        return false;
                    }
                    const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
                    for (let index = 0; index < data.length; index += 4) {
                        if (data[index + 3]! > 0 && (data[index]! < 240 || data[index + 1]! < 240 || data[index + 2]! < 240)) {
                            return true;
                        }
                    }
                    return false;
                });
                expect(interceptedWorkers.length).toBeGreaterThan(0);
                expect(await page.locator('.app-toast-failure').count()).toBe(0);
                expect(consoleProblems).toEqual([]);
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        }
    });

    it('opens URI destinations by pointer and Enter with no opener or console failure', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-external-url-${process.pid}`);
        mkdirSync(evidenceDir, { recursive: true });
        const destination = `${lifecycle.origin}/privacy-policy`;
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const sourcePage = pdf.addPage([612, 792]);
        sourcePage.drawText('Open privacy policy', {
            x: 72,
            y: 700,
            size: 18,
            font,
        });
        sourcePage.node.set(
            PDFName.of('Annots'),
            pdf.context.obj([
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [72, 694, 260, 722],
                        Border: [0, 0, 0],
                        A: {
                            S: 'URI',
                            URI: PDFString.of(destination),
                        },
                    }),
                ),
            ]),
        );
        const fallbackPage = pdf.addPage([612, 792]);
        fallbackPage.drawText('Second page with unlabeled and blocked URIs', {
            x: 72,
            y: 700,
            size: 18,
            font,
        });
        fallbackPage.node.set(
            PDFName.of('Annots'),
            pdf.context.obj([
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [72, 580, 260, 610],
                        Border: [0, 0, 0],
                        A: {
                            S: 'URI',
                            URI: PDFString.of(destination),
                        },
                    }),
                ),
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [72, 520, 260, 550],
                        Border: [0, 0, 0],
                        A: {
                            S: 'URI',
                            URI: PDFString.of('ftp://example.com/disallowed'),
                        },
                    }),
                ),
            ]),
        );
        const bytes = Buffer.from(await pdf.save());
        writeFileSync(resolve(evidenceDir, 'source.pdf'), bytes);
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_280,
                height: 900,
            },
        });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        const observations: Array<{
            input: string;
            url: string;
            opener: boolean;
        }> = [];
        let openedCount = 0;
        context.on('page', () => {
            openedCount += 1;
        });
        try {
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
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
                name: 'external-uri.pdf',
                mimeType: 'application/pdf',
                buffer: bytes,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            const page1 = page.locator('.page_container[data-page="1"]');
            await expect.poll(() => page1.getByRole('link').count()).toBe(1);
            const link = page1.getByRole('link', {
                name: 'Open privacy policy',
                exact: true,
            });
            await link.waitFor({ state: 'visible' });
            for (const input of ['pointer', 'Enter']) {
                const countBefore = openedCount;
                const openedPage = context.waitForEvent('page');
                if (input === 'pointer') {
                    await link.click();
                } else {
                    await page.locator('.page-controls-display').first().focus();
                    let reachedLink = false;
                    for (let step = 0; step < 64; step += 1) {
                        await page.keyboard.press('Tab');
                        const activeLabel = await page.evaluate(() => {
                            const active = document.activeElement;
                            if (!(active instanceof HTMLElement) || !active.closest('.page_container[data-page="1"]')) {
                                return null;
                            }
                            return active.matches('a[href], a[role="link"]') ? active.getAttribute('aria-label') : null;
                        });
                        if (activeLabel === 'Open privacy policy') {
                            reachedLink = true;
                            break;
                        }
                    }
                    expect(reachedLink).toBe(true);
                    await page.keyboard.press('Enter');
                }
                const destinationPage = await openedPage;
                await destinationPage.waitForURL(destination);
                await destinationPage.waitForLoadState('domcontentloaded');
                const opener = await destinationPage.evaluate(() => window.opener !== null);
                observations.push({
                    input,
                    url: destinationPage.url(),
                    opener,
                });
                expect(destinationPage.url()).toBe(destination);
                expect(opener).toBe(false);
                expect(openedCount).toBe(countBefore + 1);
                await destinationPage.close();
            }

            // Navigate to page 2 and verify blank-caption localized fallback and disallowed protocol rejection.
            await page
                .getByRole('button', {
                    name: 'Next Page',
                    exact: true,
                })
                .first()
                .click();
            await expect.poll(() => page.locator('.page-controls-current-primary').first().innerText()).toBe('2');
            const page2 = page.locator('.page_container[data-page="2"]');
            const fallbackLink = page2.getByRole('link', {
                name: `Link to ${destination}`,
                exact: true,
            });
            await fallbackLink.waitFor({ state: 'visible' });
            const fallbackCountBefore = openedCount;
            const fallbackOpenedPage = context.waitForEvent('page');
            await fallbackLink.click();
            const fallbackDestination = await fallbackOpenedPage;
            await fallbackDestination.waitForURL(destination);
            expect(openedCount).toBe(fallbackCountBefore + 1);
            await fallbackDestination.close();

            const blockedLink = page2.getByRole('link', {
                name: 'Link to ftp://example.com/disallowed',
                exact: true,
            });
            await blockedLink.waitFor({ state: 'visible' });
            const blockedCountBefore = openedCount;
            await blockedLink.click();
            await expect
                .poll(() => problems)
                .toEqual([
                    expect.stringContaining(
                        '[pdf-annotation-layer] Blocked unsupported annotation link {pageNumber: 2, url: ftp://example.com/disallowed}',
                    ),
                ]);
            await waitForAnimationFrames(page, 2);
            expect(openedCount).toBe(blockedCountBefore);
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            await verifyNativePdfLinks();
        } finally {
            writeFileSync(
                resolve(evidenceDir, 'result.json'),
                JSON.stringify(
                    {
                        observations,
                        problems,
                    },
                    null,
                    2,
                ),
            );
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });

    async function verifyNativePdfLinks() {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const pages = Array.from({ length: 10 }, () => pdf.addPage([520, 740]));
        pages.forEach((pdfPage, index) => {
            pdfPage.drawText(`Reading navigation fixture, page ${String(index + 1)}`, {
                font,
                size: 24,
                x: 35,
                y: 680,
            });
        });

        pages[0]!.drawText('Read Chapter Two', {
            font,
            size: 22,
            x: 35,
            y: 620,
        });
        pages[0]!.drawText('Visual Chapter Seven', {
            font,
            size: 22,
            x: 35,
            y: 588,
        });
        const destsTree = pdf.context.obj({
            Names: [PDFString.of('chapter-seven'), [pages[6]!.ref, PDFName.of('Fit')]],
        });
        pdf.catalog.set(
            PDFName.of('Names'),
            pdf.context.obj({
                Dests: destsTree,
            }),
        );
        pages[0]!.node.set(
            PDFName.of('Annots'),
            pdf.context.obj([
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [35, 618, 254, 644],
                        Border: [0, 0, 0],
                        Dest: [pages[1]!.ref, PDFName.of('Fit')],
                        Contents: PDFString.of('Read Chapter Two'),
                    }),
                ),
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [35, 586, 254, 612],
                        Border: [0, 0, 0],
                        A: {
                            S: PDFName.of('GoTo'),
                            D: PDFString.of('chapter-seven'),
                        },
                        Contents: PDFString.of('Read Chapter Seven'),
                    }),
                ),
            ]),
        );
        pages[1]!.drawText('Inset Quad Link', {
            font,
            size: 20,
            x: 64,
            y: 520,
        });
        pages[1]!.node.set(
            PDFName.of('Annots'),
            pdf.context.obj([
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [35, 618, 254, 644],
                        Border: [0, 0, 0],
                        Dest: [pages[1]!.ref, PDFName.of('Fit')],
                        Contents: PDFString.of('Stay on Chapter Two'),
                    }),
                ),
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [35, 586, 254, 612],
                        Border: [0, 0, 0],
                        A: {
                            S: PDFName.of('GoTo'),
                            D: PDFString.of('missing-destination'),
                        },
                        Contents: PDFString.of('Missing Chapter'),
                    }),
                ),
                pdf.context.register(
                    pdf.context.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [30, 495, 320, 560],
                        QuadPoints: [60, 542, 240, 542, 60, 514, 240, 514],
                        Border: [0, 0, 0],
                        Dest: [pages[2]!.ref, PDFName.of('Fit')],
                        Contents: PDFString.of('Inset Quad Link'),
                    }),
                ),
            ]),
        );
        const bytes = Buffer.from(await pdf.save());
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1_520,
                height: 900,
            },
        });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        try {
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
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
                name: 'reading-links.pdf',
                mimeType: 'application/pdf',
                buffer: bytes,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });

            const page1 = page.locator('.page_container[data-page="1"]');
            await expect.poll(() => page1.getByRole('link').count()).toBe(2);
            expect(
                await page1
                    .getByRole('link', {
                        name: 'Read Chapter Two',
                        exact: true,
                    })
                    .count(),
            ).toBe(1);
            expect(
                await page1
                    .getByRole('link', {
                        name: 'Read Chapter Seven',
                        exact: true,
                    })
                    .count(),
            ).toBe(1);

            const toolbar = page.locator('#editor-global-toolbar-host');
            const backButton = toolbar
                .getByRole('button', {
                    name: 'Back',
                    exact: true,
                })
                .first();
            const forwardButton = toolbar
                .getByRole('button', {
                    name: 'Forward',
                    exact: true,
                })
                .first();
            const readPageIndicator = () => page.locator('.page-controls-current-primary').first().innerText();
            const urlBefore = page.url();

            const tabToPage1Links = async (activateName?: string) => {
                await expect.poll(() => page1.getByRole('link').count()).toBe(2);
                await page.locator('.page-controls-display').first().focus();
                const visited: string[] = [];
                let seenFirstLink = false;
                for (let step = 0; step < 64; step += 1) {
                    await page.keyboard.press('Tab');
                    const focused = await page.evaluate(() => {
                        const active = document.activeElement;
                        if (!(active instanceof HTMLElement)) {
                            return {
                                isPage1Link: false,
                                label: null,
                            };
                        }
                        const isPage1Link =
                            active.matches('a[href], a[role="link"]') && active.closest('.page_container[data-page="1"]') !== null;
                        return {
                            isPage1Link,
                            label: isPage1Link ? active.getAttribute('aria-label') : null,
                        };
                    });
                    if (focused.isPage1Link && focused.label) {
                        seenFirstLink = true;
                        visited.push(focused.label);
                        if (activateName && focused.label === activateName) {
                            await page.keyboard.press('Enter');
                            return visited;
                        }
                    } else if (seenFirstLink) {
                        break;
                    }
                }
                return visited;
            };

            // Tab traversal encounters each named link exactly once in order.
            expect(await tabToPage1Links()).toEqual(['Read Chapter Two', 'Read Chapter Seven']);

            // Explicit destination (1 -> 2) via real Tab + Enter, then Back/Forward.
            expect(await tabToPage1Links('Read Chapter Two')).toEqual(['Read Chapter Two']);
            await expect.poll(readPageIndicator).toBe('2');
            await expect
                .poll(() => page.locator('.page_container[data-page="2"] .text-layer').innerText())
                .toContain('Reading navigation fixture, page 2');
            expect(page.url()).toBe(urlBefore);
            await backButton.click();
            await expect.poll(readPageIndicator).toBe('1');
            await expect.poll(() => backButton.isDisabled()).toBe(true);
            await forwardButton.click();
            await expect.poll(readPageIndicator).toBe('2');
            await backButton.click();
            await expect.poll(readPageIndicator).toBe('1');

            // Named catalog destination (1 -> 7) via real Tab + Enter, then Back/Forward.
            expect(await tabToPage1Links('Read Chapter Seven')).toEqual(['Read Chapter Two', 'Read Chapter Seven']);
            await expect.poll(readPageIndicator).toBe('7');
            await expect
                .poll(() => page.locator('.page_container[data-page="7"] .text-layer').innerText())
                .toContain('Reading navigation fixture, page 7');
            expect(page.url()).toBe(urlBefore);
            await backButton.click();
            await expect.poll(readPageIndicator).toBe('1');
            await forwardButton.click();
            await expect.poll(readPageIndicator).toBe('7');
            await backButton.click();
            await expect.poll(readPageIndicator).toBe('1');

            // Real pointer clicks on each link's rendered rectangle.
            const chapterSevenBox = await page1
                .getByRole('link', {
                    name: 'Read Chapter Seven',
                    exact: true,
                })
                .boundingBox();
            expect(chapterSevenBox).not.toBeNull();
            await page.mouse.click(chapterSevenBox!.x + chapterSevenBox!.width / 2, chapterSevenBox!.y + chapterSevenBox!.height / 2);
            await expect.poll(readPageIndicator).toBe('7');
            await backButton.click();
            await expect.poll(readPageIndicator).toBe('1');

            // Dragging across linked text in Select mode selects text without navigating,
            // and dragging >5px then returning near start also suppresses navigation.
            await page1
                .locator('.text-layer span, .textLayer span')
                .filter({ hasText: 'Read Chapter Two' })
                .first()
                .waitFor({ state: 'visible' });
            const linkedSpanRect = await page.evaluate(() => {
                const span = Array.from(
                    document.querySelectorAll<HTMLElement>(
                        '.page_container[data-page="1"] .text-layer span, .page_container[data-page="1"] .textLayer span',
                    ),
                ).find((candidate) => candidate.textContent?.includes('Read Chapter Two'));
                const rect = span?.getBoundingClientRect();
                if (!rect) {
                    throw new Error('Missing text span under Read Chapter Two link');
                }
                return {
                    left: rect.left,
                    right: rect.right,
                    midY: rect.top + rect.height / 2,
                };
            });
            await page.mouse.move(linkedSpanRect.left + 4, linkedSpanRect.midY);
            await page.mouse.down();
            await page.mouse.move(linkedSpanRect.right - 4, linkedSpanRect.midY, { steps: 12 });
            await page.mouse.up();
            const selectedLinkText = await page.evaluate(() => window.getSelection()?.toString().trim() ?? '');
            expect(selectedLinkText).toContain('Read Chapter');
            expect(await readPageIndicator()).toBe('1');

            await page.mouse.move(linkedSpanRect.left + 8, linkedSpanRect.midY);
            await page.mouse.down();
            await page.mouse.move(linkedSpanRect.left + 48, linkedSpanRect.midY, { steps: 6 });
            await page.mouse.move(linkedSpanRect.left + 9, linkedSpanRect.midY, { steps: 6 });
            await page.mouse.up();
            await waitForAnimationFrames(page, 2);
            expect(await readPageIndicator()).toBe('1');

            const chapterTwoBox = await page1
                .getByRole('link', {
                    name: 'Read Chapter Two',
                    exact: true,
                })
                .boundingBox();
            expect(chapterTwoBox).not.toBeNull();
            await page.mouse.click(chapterTwoBox!.x + chapterTwoBox!.width / 2, chapterTwoBox!.y + chapterTwoBox!.height / 2);
            await expect.poll(readPageIndicator).toBe('2');

            // Same-page link must not produce a new Back entry; missing named dest must not jump.
            const page2 = page.locator('.page_container[data-page="2"]');
            await page2
                .getByRole('link', {
                    name: 'Stay on Chapter Two',
                    exact: true,
                })
                .click();
            await waitForAnimationFrames(page, 2);
            expect(await readPageIndicator()).toBe('2');
            await page2
                .getByRole('link', {
                    name: 'Missing Chapter',
                    exact: true,
                })
                .click();
            await waitForAnimationFrames(page, 2);
            expect(await readPageIndicator()).toBe('2');

            // Inset quad link gets a scoped SVG clipPath and paints a visible interior focus fill on keyboard Tab.
            await page.locator('.page-controls-display').first().focus();
            let focusedQuadLink: {
                clipPath: string;
                clipPathId: string | null;
                backgroundColor: string;
                boxShadow: string;
            } | null = null;
            for (let step = 0; step < 96; step += 1) {
                await page.keyboard.press('Tab');
                const probe = await page.evaluate(() => {
                    const active = document.activeElement;
                    if (!(active instanceof HTMLElement) || active.getAttribute('aria-label') !== 'Inset Quad Link') {
                        return null;
                    }
                    const section = active.closest<HTMLElement>('section.linkAnnotation');
                    const clipPath = section?.querySelector<SVGClipPathElement>('clipPath[id]');
                    const style = getComputedStyle(active);
                    return {
                        clipPath: section?.style.clipPath ?? '',
                        clipPathId: clipPath?.id ?? null,
                        backgroundColor: style.backgroundColor,
                        boxShadow: style.boxShadow,
                    };
                });
                if (probe) {
                    focusedQuadLink = probe;
                    break;
                }
            }
            expect(focusedQuadLink).not.toBeNull();
            expect(focusedQuadLink!.clipPathId).toMatch(/_evb_\d+_\d+$/u);
            expect(focusedQuadLink!.clipPath).toContain(`#${focusedQuadLink!.clipPathId!}`);
            expect(focusedQuadLink!.backgroundColor).not.toBe('rgba(0, 0, 0, 0)');
            expect(focusedQuadLink!.boxShadow).not.toBe('none');

            await backButton.click();
            await expect.poll(readPageIndicator).toBe('1');
            expect(page.url()).toBe(urlBefore);
            expect(problems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }
});
