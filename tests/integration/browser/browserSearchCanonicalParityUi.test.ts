import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {build} from 'esbuild';
import type {Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {collectConsoleProblems, lifecycle, openPdfFromChooser} from './documentLifecycleTestHelpers';

describe('P2-08 browser canonical visible-search parity: forms.pdf (D14)', () => {
    let page: Page;
    let consoleProblems: string[] = [];

    beforeAll(async () => {
        page = await lifecycle.browser.newPage({
            viewport: {
                width: 1280,
                height: 900,
            },
        });
        consoleProblems = collectConsoleProblems(page);
        await page.addInitScript(() => {
            localStorage.setItem('pdfHighlightMode', 'dom');
        });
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
    });

    afterAll(async () => {
        await page?.context().close();
    });

    it('returns 0 hits for forms.pdf widget appearances', async () => {
        const searchInput = page.locator('.document-search-bar input:visible').first();
        for (const query of ['VISIBLE', 'REMOVED-SECRET']) {
            // The previous query also returns no hits. Require a new search.
            await searchInput.clear();
            await searchInput.press('Enter');
            await expect.poll(() => page.locator('.document-search-results:visible').first().innerText()).toContain('Enter a search term');
            await searchInput.fill(query);
            await searchInput.press('Enter');
            await expect
                .poll(() => page.locator('.document-search-results:visible').first().textContent(), {timeout: 30_000})
                .toContain('No results found');
            expect(await page.locator('.document-search-result:visible').count()).toBe(0);
        }
        expect(consoleProblems).toEqual([]);
    });
});

describe('P2-08 browser canonical visible-search parity: S2 crop boundary (D13, D15)', () => {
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
        attachedWords?: ReadonlyArray<{text: string; x: number; y: number; width: number; height: number}>;
    }

    let s2Page: Page;
    let s2Buffer: Buffer;
    let desktopReferences: IDesktopS2Reference[] = [];

    beforeAll(async () => {
        s2Buffer = readFileSync(resolve(process.cwd(), 'tests/fixtures/pdf-text/s2-crop-boundary.pdf'));
        const pdfjsLegacy = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const {createPdfjsNodeDocumentOptions} = await import('@electron/features/search/pdfjsPageTexts');
        const {readPdfjsPageText} = await import('@pdf-core/pdfjsPageText');
        const {findPdfSearchMatches} = await import('@pdf-core/pdfSearchAlgorithms');
        const {buildPdfSearchExcerpt} = await import('@pdf-core/pdfSearchCore');
        const {createSearchPageWordIndex, collectSearchMatchWordsFromIndex} = await import('@pdf-core/collectSearchMatchWords');
        const {getPdfjsPageViewBox} = await import('@pdf-core/pdfjsTextGeometry');
        const {SEARCH_EXCERPT_CONTEXT_CHARS} = await import('@contracts/search');

        desktopReferences = [];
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
                const excerpt = buildPdfSearchExcerpt(desktopData.text, match.startOffset, match.endOffset, SEARCH_EXCERPT_CONTEXT_CHARS);
                const wordIndex = createSearchPageWordIndex(desktopData);
                const attachedWords = wordIndex
                    ? collectSearchMatchWordsFromIndex(wordIndex, match.startOffset, match.endOffset)
                    : undefined;
                const pageBox = getPdfjsPageViewBox(desktopPage);
                desktopReferences.push({
                    query,
                    pageNumber,
                    startOffset: match.startOffset,
                    endOffset: match.endOffset,
                    excerpt,
                    pageWidth: pageBox.pageWidth,
                    pageHeight: pageBox.pageHeight,
                    ...(attachedWords === undefined ? {} : {attachedWords}),
                });
                desktopPage.cleanup();
            }
        } finally {
            await desktopTask.destroy();
        }

        // Exercise the real browser capability directly. It stages its own
        // revision below, so a second UI import would test a different document.
        const [entryBundle, opfsWorkerBundle, searchWorkerBundle] = await Promise.all([
            build({
                bundle: true,
                format: 'esm',
                platform: 'browser',
                sourcemap: false,
                stdin: {
                    contents: [
                        "import {browserDocumentStore} from '@app/platform/browserDocumentStore';",
                        "import {createBrowserSearchCapability} from '@app/platform/browser-api/createBrowserSearchCapability';",
                        'Reflect.set(window, "__evbS2SearchParityApi", {browserDocumentStore, createBrowserSearchCapability});',
                    ].join('\n'),
                    loader: 'ts',
                    resolveDir: process.cwd(),
                },
                tsconfig: resolve(process.cwd(), 'tsconfig.json'),
                write: false,
            }),
            build({
                bundle: true,
                entryPoints: [resolve(process.cwd(), 'app/platform/browser/opfsStore.worker.ts')],
                format: 'esm',
                platform: 'browser',
                sourcemap: false,
                tsconfig: resolve(process.cwd(), 'tsconfig.json'),
                write: false,
            }),
            build({
                bundle: true,
                entryPoints: [resolve(process.cwd(), 'app/platform/browser-api/browserSearch.worker.ts')],
                format: 'esm',
                platform: 'browser',
                sourcemap: false,
                tsconfig: resolve(process.cwd(), 'tsconfig.json'),
                write: false,
            }),
        ]);
        s2Page = await lifecycle.browser.newPage();
        const parityUrl = `${lifecycle.origin}/__s2-search-parity`;
        const jsRoutes = new Map<string, string>([
            ['/__s2-search-parity-entry.js', entryBundle.outputFiles[0]!.text],
            ['/opfsStore.worker.ts', opfsWorkerBundle.outputFiles[0]!.text],
            ['/browserSearch.worker.ts', searchWorkerBundle.outputFiles[0]!.text],
        ]);
        await s2Page.route(`${lifecycle.origin}/**`, async (route) => {
            const pathname = new URL(route.request().url()).pathname;
            if (pathname === '/__s2-search-parity') {
                await route.fulfill({
                    contentType: 'text/html',
                    body: '<!doctype html><html><body><script type="module" src="/__s2-search-parity-entry.js"></script></body></html>',
                });
                return;
            }
            const script = jsRoutes.get(pathname);
            if (script !== undefined) {
                await route.fulfill({
                    contentType: 'text/javascript',
                    body: script,
                });
                return;
            }
            await route.continue();
        });
        await s2Page.goto(parityUrl, {waitUntil: 'domcontentloaded'});
        await s2Page.waitForFunction(() => Boolean(Reflect.get(window, '__evbS2SearchParityApi')));
    });

    afterAll(async () => {
        await s2Page?.context().close();
    });

    it('matches desktop S2 capability offsets, excerpts, and word geometry verbatim', async () => {
        expect(desktopReferences.map((ref) => [ref.query, ref.pageNumber, ref.startOffset, ref.endOffset])).toEqual([
            ['INSIDE_100', 1, 0, 10],
            ['X', 1, 11, 12],
            ['VISIBLE_275', 2, 2, 13],
        ]);

        const browserCapabilityResults = (await s2Page.evaluate(
            async (rawBytes) => {
                const {browserDocumentStore, createBrowserSearchCapability} = Reflect.get(window, '__evbS2SearchParityApi') as {
                    browserDocumentStore: {
                        createStoredDocument: (
                            name: string,
                            bytes: Uint8Array,
                            options: {mimeType: string; kind: string; retention: string; saveKind: string},
                        ) => Promise<string>;
                    };
                    createBrowserSearchCapability: () => {
                        capability: {run: (ref: string, query: string) => Promise<unknown>};
                        clearSearchCaches: (ref: string) => Promise<void>;
                    };
                };
                const bytes = new Uint8Array(rawBytes);
                const ref = await browserDocumentStore.createStoredDocument('s2-crop-boundary-parity.pdf', bytes, {
                    mimeType: 'application/pdf',
                    kind: 'source',
                    retention: 'transient',
                    saveKind: 'pdf',
                });
                const {capability, clearSearchCaches} = createBrowserSearchCapability();
                try {
                    const out: Record<string, unknown> = {};
                    for (const query of ['INSIDE_100', 'X', 'VISIBLE_275', 'OUTSIDE_100', 'LEFT']) {
                        out[query] = await capability.run(ref, query);
                    }
                    return out;
                } finally {
                    await clearSearchCaches(ref);
                }
            },
            [...s2Buffer],
        )) as Record<string, unknown>;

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
    });
});
