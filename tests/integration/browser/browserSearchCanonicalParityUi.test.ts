import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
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
        normalizedBox: {
            x: number;
            y: number;
            width: number;
            height: number;
        };
        attachedWords?: ReadonlyArray<{text: string; x: number; y: number; width: number; height: number}>;
    }

    let s2Page: Page;
    let s2Buffer: Buffer;
    let consoleProblems: string[] = [];
    let desktopReferences: IDesktopS2Reference[] = [];

    beforeAll(async () => {
        s2Buffer = readFileSync(resolve(process.cwd(), 'tests/fixtures/pdf-text/s2-crop-boundary.pdf'));
        const pdfjsLegacy = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const {createPdfjsNodeDocumentOptions} = await import('@electron/features/search/pdfjsPageTexts');
        const {readPdfjsPageText} = await import('@pdf-core/pdfjsPageText');
        const {findPdfSearchMatches} = await import('@pdf-core/pdfSearchAlgorithms');
        const {buildPdfSearchExcerpt} = await import('@pdf-core/pdfSearchCore');
        const {createSearchPageWordIndex, collectSearchMatchWordsFromIndex} = await import('@pdf-core/collectSearchMatchWords');
        const {extractPdfjsWordBoxesFromOperatorList, getPdfjsPageViewBox} = await import('@pdf-core/pdfjsTextGeometry');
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

        s2Page = await lifecycle.browser.newPage({
            viewport: {
                width: 1280,
                height: 900,
            },
        });
        consoleProblems = collectConsoleProblems(s2Page);
        await s2Page.addInitScript(() => {
            localStorage.setItem('pdfHighlightMode', 'dom');
        });
        await openPdfFromChooser(s2Page, {
            name: 's2-crop-boundary.pdf',
            mimeType: 'application/pdf',
            buffer: s2Buffer,
        });
        await s2Page.locator('.page_container--rendered canvas').first().waitFor({state: 'visible', timeout: 30_000});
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
    });

    it('matches desktop S2 rendered UI search excerpts and painted highlight rectangles', async () => {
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
        expect(consoleProblems).toEqual([]);
    });
});
