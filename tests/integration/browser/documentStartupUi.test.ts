import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {PDFDocument, PDFName, PDFString, StandardFonts} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    openPdfFromChooser,
    addNote,
    noteTexts,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it('keeps the viewport center document point through fit changes and view rotation (R3)', async () => {
        const pdf = await PDFDocument.create();
        for (let index = 0; index < 16; index += 1) {
            pdf.addPage([600, 2_400]).drawText(`Reading page ${String(index + 1)}`, {
                x: 40,
                y: 1_000,
            });
        }
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_200,
                height: 900,
            },
        });
        const viewport = page.locator('.workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]');
        const readingPage = page.locator('.workspace-host[data-workspace-active="true"] .page_container[data-page="7"]');
        const problems = collectConsoleProblems(page);
        const settle = async () => {
            const outcome = await page.evaluate(`(async () => {
                const {waitForViewerSettled} = await import('/_nuxt/modules/viewer-invariants/waitForViewerSettled.ts');
                return waitForViewerSettled();
            })()`);
            expect(outcome).toMatchObject({settled: true});
        };
        const customZoom = async () => {
            await page.locator('#editor-global-toolbar-host .zoom-controls-display:visible').click();
            await page.locator('.zoom-chip-custom-input').fill('200');
            await page.locator('.zoom-chip-custom-input').press('Enter');
            await settle();
        };
        const position = async (x: number, y: number) => {
            // Setup may place the viewport directly. The operations below use
            // trusted toolbar/menu input and are measured from rendered boxes.
            await viewport.evaluate((element) => {
                const first = element.querySelector('.page_container')!.getBoundingClientRect();
                element.scrollTop = 6 * (first.height + 20);
            });
            await readingPage.waitFor({state: 'attached'});
            await readingPage.evaluate(
                (element, point) => {
                    const container = element.closest<HTMLElement>('[data-document-viewer-chassis-viewport]')!;
                    const box = element.getBoundingClientRect();
                    const frame = container.getBoundingClientRect();
                    container.scrollLeft += box.left - frame.left - container.clientLeft + box.width * point.x - container.clientWidth / 2;
                    container.scrollTop += box.top - frame.top - container.clientTop + box.height * point.y - container.clientHeight / 2;
                },
                {
                    x,
                    y,
                },
            );
            await settle();
        };
        const read = () =>
            readingPage.evaluate((element) => {
                const container = element.closest<HTMLElement>('[data-document-viewer-chassis-viewport]')!;
                const box = element.getBoundingClientRect();
                const frame = container.getBoundingClientRect();
                return {
                    x: (frame.left + container.clientLeft + container.clientWidth / 2 - box.left) / box.width,
                    y: (frame.top + container.clientTop + container.clientHeight / 2 - box.top) / box.height,
                    width: box.width,
                    height: box.height,
                };
            });
        const observations: unknown[] = [];
        const check = async (
            operation: string,
            expected: {
                x: number;
                y: number;
            },
        ) => {
            await settle();
            const actual = await read();
            const errorX = (actual.x - expected.x) * actual.width;
            const errorY = (actual.y - expected.y) * actual.height;
            observations.push({
                operation,
                expected,
                actual,
                errorX,
                errorY,
            });
            expect.soft(Math.abs(errorX), `${operation}: horizontal document point drift`).toBeLessThanOrEqual(1);
            expect.soft(Math.abs(errorY), `${operation}: vertical document point drift`).toBeLessThanOrEqual(1);
        };
        const rotate = async (direction: 'Clockwise' | 'Counterclockwise') => {
            const item = (text: string) =>
                page.getByRole('menuitem', {
                    name: text,
                    exact: true,
                });
            await page
                .getByRole('button', {
                    name: 'Menu',
                    exact: true,
                })
                .click();
            await item('View').click();
            await item(`Rotate View ${direction}`).click();
        };
        try {
            await openPdfFromChooser(page, {
                name: 'r3-reading-place.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await settleActiveOpen(page);
            await customZoom();
            for (const fit of ['Fit Width', 'Fit Height', 'Fit Width']) {
                await position(0.5, 0.63);
                const before = await read();
                await page.locator('#editor-global-toolbar-host .zoom-controls-display:visible').click();
                await page
                    .locator('.zoom-dropdown')
                    .getByRole('button', {
                        name: fit,
                        exact: true,
                    })
                    .click();
                await check(fit, before);
            }
            await customZoom();
            await position(0.4, 0.63);
            const before = await read();
            await rotate('Clockwise');
            await check('rotation 0 to 90', {
                x: 1 - before.y,
                y: before.x,
            });
            await rotate('Counterclockwise');
            await check('rotation 90 to 0', before);
            expect(problems).toEqual([]);
        } finally {
            console.info('R3 center observations', JSON.stringify(observations));
            await page.context().close();
        }
    }, 120_000);

    it('keeps compatible PDF.js assets and unsaved work when a deployment changes in an open tab', async () => {
        const evidenceDir = resolve(process.cwd(), '.devkit/browser-pdfjs-deployment');
        mkdirSync(evidenceDir, {recursive: true});
        const version = readFileSync(resolve('public/pdf/.pdfjs-version'), 'utf8').trim();
        const nextVersion = `${version}-next-deployment`;
        const worker = readFileSync(resolve('public/pdf/pdf.worker.min.mjs'), 'utf8');
        expect(worker).toContain(version);
        const nextWorker = worker.replaceAll(version, nextVersion);
        const requests: Array<{
            path: string;
            afterDeployment: boolean;
        }> = [];
        let deployed = false;
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_200,
                height: 900,
            },
        });
        const problems = collectConsoleProblems(page);
        const active = page.locator('.workspace-host[data-workspace-active="true"]');
        try {
            // The existing server retains content-addressed files, as a clean
            // source deploy does. Only the current, mutable deployment changes.
            // Routing also disables HTTP cache, so a cached worker cannot pass.
            await page.context().route(
                (url) => url.pathname.startsWith('/pdf/'),
                async (route) => {
                    const path = new URL(route.request().url()).pathname;
                    requests.push({
                        path,
                        afterDeployment: deployed,
                    });
                    if (deployed && path === '/pdf/pdf.worker.min.mjs') {
                        await route.fulfill({
                            contentType: 'text/javascript',
                            body: nextWorker,
                        });
                    } else if (deployed && path === '/pdf/.pdfjs-version') {
                        await route.fulfill({body: `${nextVersion}\n`});
                    } else {
                        await route.continue();
                    }
                },
            );
            const makePdf = async (label: string) => {
                const pdf = await PDFDocument.create();
                pdf.addPage([400, 600]).drawText(label, {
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
            const firstTab = page.getByRole('tab').filter({hasText: 'Before deployment.pdf'});
            await expect.poll(() => firstTab.getAttribute('class')).toContain('is-dirty');
            const documentToken = await page.evaluate(() => {
                const token = crypto.randomUUID();
                Reflect.set(window, '__pdfjsDeploymentDocument', token);
                return token;
            });
            deployed = true;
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
            await (await chooser).setFiles(await makePdf('After deployment'));
            await expect.poll(() => active.locator('.textLayer').first().textContent()).toContain('After deployment');
            await active.locator('.page_container--rendered canvas').first().waitFor({state: 'visible'});
            await settleActiveOpen(page);
            const workers = requests.filter((request) => request.path.endsWith('/pdf.worker.min.mjs'));
            expect(workers.some((request) => request.afterDeployment)).toBe(true);
            expect(new Set(workers.map((request) => request.path)).size).toBe(1);
            expect(await page.evaluate(() => Reflect.get(window, '__pdfjsDeploymentDocument'))).toBe(documentToken);
            await firstTab.click();
            await expect.poll(() => active.locator('.textLayer').first().textContent()).toContain('Before deployment');
            await active.locator('.page_container--rendered canvas').first().waitFor({state: 'visible'});
            expect(await firstTab.getAttribute('class')).toContain('is-dirty');
            const download = page.waitForEvent('download');
            await page.locator('.save-split-primary:visible').first().click();
            const savedPath = resolve(evidenceDir, 'preserved.pdf');
            await (await download).saveAs(savedPath);
            expect(noteTexts(await PDFDocument.load(readFileSync(savedPath)))).toContain('Unsaved across deployment');
            await page.screenshot({path: resolve(evidenceDir, 'preserved.png')});
            expect(problems).toEqual([]);
        } finally {
            writeFileSync(resolve(evidenceDir, 'requests.json'), JSON.stringify(requests, null, 2));
            writeFileSync(resolve(evidenceDir, 'console.json'), JSON.stringify(problems, null, 2));
            await page.context().close();
        }

        // The modern PDF.js builds and their ES2025 polyfill render when post-Chrome-128 APIs are absent in main and worker realms.
        {
            const chrome128MissingApisScript = `(() => {
            const targets = [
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
                    throw new Error('Failed to remove post-Chrome-128 API: ' + String(key));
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
            try {
                await page.context().route(
                    (url) => /\/pdf\/(?:[a-f0-9]{64}\/)?pdf\.worker\.min\.mjs$/u.test(url.pathname),
                    async (route) => {
                        const pathname = new URL(route.request().url()).pathname;
                        interceptedWorkers.push(pathname);
                        const response = await route.fetch();
                        const workerSource = await response.text();
                        const headers = {...response.headers()};
                        delete headers['content-length'];
                        delete headers['content-encoding'];
                        await route.fulfill({
                            status: response.status(),
                            headers,
                            contentType: 'text/javascript; charset=utf-8',
                            body: `if (typeof DedicatedWorkerGlobalScope === 'undefined' || !(self instanceof DedicatedWorkerGlobalScope)) { throw new Error('Expected PDF.js worker to run in a DedicatedWorkerGlobalScope'); }\n${chrome128MissingApisScript}\n${workerSource}`,
                        });
                    },
                );
                await page.addInitScript(chrome128MissingApisScript);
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
                    const {data} = context.getImageData(0, 0, canvas.width, canvas.height);
                    for (let index = 0; index < data.length; index += 4) {
                        if (data[index + 3]! > 0 && (data[index]! < 240 || data[index + 1]! < 240 || data[index + 2]! < 240)) {
                            return true;
                        }
                    }
                    return false;
                });
                expect(interceptedWorkers.some((pathname) => /\/pdf\/[a-f0-9]{64}\/pdf\.worker\.min\.mjs$/u.test(pathname))).toBe(true);
                expect(await page.locator('.app-toast-failure').count()).toBe(0);
                expect(consoleProblems).toEqual([]);
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        }
    }, 90_000);

    it('retains a fully visible short indicator page while the center enters a tall page', async () => {
        const pdf = await PDFDocument.create();
        pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
        pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (const [index, height] of [120, 1_000, 600].entries()) {
            pdf.addPage([400, height]).drawText(`Mixed-size reading page ${String(index + 1)}`, {
                x: 24,
                y: height - 40,
                size: 16,
                font,
            });
        }
        const bytes = Buffer.from(await pdf.save());
        const evidenceDir = resolve(process.cwd(), '.devkit/lane-a-rux2', `app-${String(process.pid)}`);
        mkdirSync(evidenceDir, {recursive: true});
        writeFileSync(resolve(evidenceDir, 'source.pdf'), bytes);
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 900,
                height: 700,
            },
        });
        const problems = collectConsoleProblems(page);
        const observations: unknown[] = [];
        try {
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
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
                name: 'mixed-size-reading.pdf',
                mimeType: 'application/pdf',
                buffer: bytes,
            });
            await page.locator('.page_container[data-page="1"] .page_canvas canvas').first().waitFor({state: 'visible'});
            const readPosition = () =>
                page.evaluate(() => {
                    const first = document.querySelector<HTMLElement>('.page_container[data-page="1"]')!;
                    const second = document.querySelector<HTMLElement>('.page_container[data-page="2"]')!;
                    const viewport = first.closest<HTMLElement>('[data-document-viewer-chassis-viewport]')!;
                    const view = viewport.getBoundingClientRect();
                    const rects = [first, second].map((element) => {
                        const rect = element.getBoundingClientRect();
                        const width = Math.max(0, Math.min(rect.right, view.left + viewport.clientWidth) - Math.max(rect.left, view.left));
                        const height = Math.max(0, Math.min(rect.bottom, view.top + viewport.clientHeight) - Math.max(rect.top, view.top));
                        return {
                            top: rect.top,
                            bottom: rect.bottom,
                            height: rect.height,
                            fraction: (width * height) / (rect.width * rect.height),
                            fullyVisible: width >= rect.width && height >= rect.height,
                        };
                    });
                    return {
                        indicator: document.querySelector('.page-controls-current-primary')!.textContent!.trim(),
                        top: viewport.scrollTop,
                        centerY: view.top + viewport.clientHeight / 2,
                        rects,
                    };
                });
            await expect.poll(() => page.locator('.page-controls-current-primary').first().innerText()).toBe('1');
            const before = await readPosition();
            observations.push({
                step: 'open',
                ...before,
            });
            const viewer = page.locator('[data-document-viewer-chassis-viewport]').first();
            await viewer.hover();
            // Put the center inside page 2, rather than exactly on its edge
            // when the fit scale makes the initial distance ten pixels.
            await page.mouse.wheel(0, Math.ceil(before.rects[1]!.top - before.centerY) + 1);
            await expect.poll(async () => (await readPosition()).top).toBeGreaterThan(before.top);
            await page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
            const after = await readPosition();
            observations.push({
                step: 'trusted-wheel',
                ...after,
            });
            await page.screenshot({path: resolve(evidenceDir, 'retained.png')});
            expect(after.rects[0]!.fullyVisible).toBe(true);
            expect(after.centerY).toBeGreaterThan(after.rects[1]!.top);
            expect(after.rects[0]!.fraction).toBeGreaterThan(after.rects[1]!.fraction);
            await expect.poll(() => page.locator('.page-controls-current-primary').first().innerText()).toBe('1');
            await page.mouse.wheel(0, 80);
            await expect.poll(async () => (await readPosition()).top).toBeGreaterThan(after.top);
            await page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
            const partial = await readPosition();
            observations.push({
                step: 'greatest-fraction',
                ...partial,
            });
            expect(partial.rects[0]!.fullyVisible).toBe(false);
            expect(partial.rects[0]!.fraction).toBeGreaterThan(partial.rects[1]!.fraction);
            await expect.poll(() => page.locator('.page-controls-current-primary').first().innerText()).toBe('1');
            await page.mouse.wheel(0, 300);
            await expect.poll(async () => (await readPosition()).rects[0]!.fraction).toBe(0);
            await expect.poll(() => page.locator('.page-controls-current-primary').first().innerText()).toBe('2');
            observations.push({
                step: 'short-page-left-viewport',
                ...(await readPosition()),
            });
            await page.screenshot({path: resolve(evidenceDir, 'advanced.png')});
            expect(problems).toEqual([]);
        } finally {
            writeFileSync(resolve(evidenceDir, 'observations.json'), JSON.stringify(observations, null, 2));
            writeFileSync(resolve(evidenceDir, 'console.json'), JSON.stringify(problems, null, 2));
            try {
                await page.context().close();
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        }
    }, 90_000);

    it('opens URI destinations by pointer and Enter with no opener or console failure', async () => {
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-external-url-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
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
            await link.waitFor({state: 'visible'});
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
            await fallbackLink.waitFor({state: 'visible'});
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
            await blockedLink.waitFor({state: 'visible'});
            const blockedCountBefore = openedCount;
            await blockedLink.click();
            await page.waitForTimeout(300);
            expect(openedCount).toBe(blockedCountBefore);
            expect(problems).toEqual([
                expect.stringContaining(
                    '[pdf-annotation-layer] Blocked unsupported annotation link {pageNumber: 2, url: ftp://example.com/disallowed}',
                ),
            ]);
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
    }, 120_000);

    async function verifyNativePdfLinks() {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const pages = Array.from({length: 10}, () => pdf.addPage([520, 740]));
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
                .filter({hasText: 'Read Chapter Two'})
                .first()
                .waitFor({state: 'visible'});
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
            await page.mouse.move(linkedSpanRect.right - 4, linkedSpanRect.midY, {steps: 12});
            await page.mouse.up();
            const selectedLinkText = await page.evaluate(() => window.getSelection()?.toString().trim() ?? '');
            expect(selectedLinkText).toContain('Read Chapter');
            expect(await readPageIndicator()).toBe('1');

            await page.mouse.move(linkedSpanRect.left + 8, linkedSpanRect.midY);
            await page.mouse.down();
            await page.mouse.move(linkedSpanRect.left + 48, linkedSpanRect.midY, {steps: 6});
            await page.mouse.move(linkedSpanRect.left + 9, linkedSpanRect.midY, {steps: 6});
            await page.mouse.up();
            await page.waitForTimeout(200);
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
            await page.waitForTimeout(250);
            expect(await readPageIndicator()).toBe('2');
            await page2
                .getByRole('link', {
                    name: 'Missing Chapter',
                    exact: true,
                })
                .click();
            await page.waitForTimeout(250);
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

    it('starts and opens a PDF without desktop diagnostics or recovery warnings under an Electron-shaped user agent', async () => {
        try {
            // Embedded Electron-based browsers report this user agent without
            // installing the EVB preload bridge.
            const page = await lifecycle.browser.newPage({
                userAgent:
                    'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) T3Code(Nightly)/0.0.44 Chrome/146.0.0.0 Electron/44.4.2 Safari/537.36',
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
            expect(await page.evaluate(() => 'electronAPI' in window)).toBe(false);
            expect(await page.locator('.app-toast-failure').count()).toBe(0);

            const chooserPromise = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (await chooserPromise).setFiles(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'));
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            await page.evaluate(async () => {
                const testApi = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi | undefined;
                if (!(await testApi?.waitForActiveDocumentOpenSettled?.())) {
                    throw new Error('Active browser document did not settle');
                }
            });
            await expect
                .poll(() => page.locator('[data-tab-list] [role="tab"][aria-selected="true"]').textContent())
                .toContain('generated-text.pdf');

            // The reported tab opened in the background. Headless Chromium
            // keeps every page visible, so emulate the tab being hidden and
            // shown again; showing it heartbeats the recovery lease.
            for (const visibilityState of ['hidden', 'visible']) {
                await page.evaluate(
                    (nextState) =>
                        new Promise<void>((resolveVisibility) => {
                            Object.defineProperty(document, 'visibilityState', {
                                configurable: true,
                                get: () => nextState,
                            });
                            document.dispatchEvent(new Event('visibilitychange'));
                            setTimeout(resolveVisibility, 0);
                        }),
                    visibilityState,
                );
            }

            expect(await page.locator('.app-toast-failure').count()).toBe(0);
            expect(consoleProblems).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);

    it('opens the Start file chooser in the click while the workspace chunk is still loading', async () => {
        const workspaceModuleRequested = Promise.withResolvers<undefined>();
        const releaseWorkspaceModule = Promise.withResolvers<undefined>();
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            const consoleProblems = collectConsoleProblems(page);
            // Start paints from the tab while the workspace chunk loads. Holding
            // the workspace module keeps that state for as long as the test needs.
            await page.route(
                (url) => url.pathname.endsWith('/workspace-shell/components/DocumentWorkspace.vue') && !url.searchParams.has('vue'),
                async (route) => {
                    workspaceModuleRequested.resolve(undefined);
                    await releaseWorkspaceModule.promise;
                    await route.continue();
                },
            );
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await workspaceModuleRequested.promise;
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);

            // A browser shows a file chooser only within the click's 5 s user
            // activation.
            const chooserPromise = page.waitForEvent('filechooser', {timeout: 5_000});
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            const chooser = await chooserPromise;
            releaseWorkspaceModule.resolve(undefined);
            await chooser.setFiles(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'));
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 30_000,
            });
            await expect
                .poll(() => page.locator('[data-tab-list] [role="tab"][aria-selected="true"]').textContent())
                .toContain('generated-text.pdf');
            expect(consoleProblems).toEqual([]);
        } finally {
            releaseWorkspaceModule.resolve(undefined);
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);

    it('shows a literal percent sequence in a browser file name exactly on its tab', async () => {
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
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
            const chooser = await chooserPromise;
            await chooser.setFiles({
                name: 'report%20final.pdf',
                mimeType: 'application/pdf',
                buffer: readFileSync(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf')),
            });

            await page.locator('.page_container--rendered canvas').first().waitFor({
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
            await expect.poll(() => activeTab.textContent()).toContain('report%20final.pdf');
            await expect.poll(() => activeTab.getAttribute('aria-label')).toBe('report%20final.pdf');
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 90_000);
});
