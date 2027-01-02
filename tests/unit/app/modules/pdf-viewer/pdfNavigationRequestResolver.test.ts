// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { findPdfSearchMatches } from '@pdf-core';
import type { ISearchMatchOptions } from '@contracts/search';
import { cast } from '@tests/helpers/cast';
import {
    resolvePdfNavigationAnchor,
    resolvePdfNavigationTarget,
    resolveTextAnchorRect,
} from '@app/modules/pdf-viewer/runtime/viewport/pdfNavigationRequestResolver';
import type { IDocumentNavigationRequest } from '@app/modules/document-viewer/public/navigation';

vi.mock('@app/platform/browser-api/public', () => ({
    matchBrowserSearchPageWindowInWorker: vi.fn(
        async (text: string, query: string, options: ISearchMatchOptions, maxMatches: number, resultOffset: number) => {
            const all = options.useRegex
                ? [...text.matchAll(new RegExp(query, options.matchCase ? 'gu' : 'giu'))]
                      .filter(([match]) => match.length > 0)
                      .map((match) => ({
                          startOffset: match.index,
                          endOffset: match.index + match[0].length,
                      }))
                : findPdfSearchMatches(text, query, options);
            const sliced = all.slice(resultOffset, resultOffset + maxMatches);
            return {
                matches: sliced.map((match, index) => ({
                    ...match,
                    pageMatchIndex: resultOffset + index,
                })),
                truncated: all.length > resultOffset + maxMatches,
            };
        },
    ),
}));

function request(overrides: Partial<IDocumentNavigationRequest> = {}): IDocumentNavigationRequest {
    return {
        target: {
            kind: 'page',
            page: 2,
        },
        alignment: 'page-top',
        readiness: 'page-canvas',
        source: 'toolbar',
        supersession: 'latest-wins',
        ...overrides,
    };
}

function textPage(number: number, left: number, top: number, width: number, height: number, contents: (string | HTMLBRElement)[]) {
    const page = document.createElement('div');
    page.className = 'page_container';
    page.dataset.page = String(number);
    page.getBoundingClientRect = () => cast<DOMRect>({ left, top, width, height });
    const textLayer = document.createElement('div');
    textLayer.className = 'text-layer';
    const spans = contents.map((content) => {
        if (typeof content !== 'string') {
            return content;
        }
        const span = document.createElement('span');
        span.textContent = content;
        return span;
    });
    textLayer.append(...spans);
    page.append(textLayer);
    const container = document.createElement('div');
    container.append(page);
    return { container, spans, textLayer };
}

function needlePage(...contents: string[]) {
    const { container, spans } = textPage(2, 10, 10, 100, 200, contents);
    const second = spans[1]!;
    Range.prototype.getBoundingClientRect = vi.fn(function (this: Range) {
        return cast<DOMRect>(
            this.startContainer === second.firstChild
                ? {
                      left: 50,
                      top: 110,
                      width: 20,
                      height: 10,
                  }
                : {
                      left: 30,
                      top: 50,
                      width: 20,
                      height: 10,
                  },
        );
    });
    return container;
}

function hyphenatedPage(lastLine: string) {
    const lineBreak = document.createElement('br');
    lineBreak.setAttribute('role', 'presentation');
    const { container, spans } = textPage(80, 0, 0, 500, 1000, ['относительным ускоре-', lineBreak, 'ниями, а слагаемое', lastLine]);
    return { container, line1: spans[0]!, line2: spans[2]!, line3: spans[3]! };
}

describe('PDF navigation request resolver', () => {
    it('places a restored reading point exactly where the reader left it', () => {
        const anchor = {
            page: 4,
            pageXFraction: 0.25,
            pageYFraction: 0.6,
            viewportXFraction: 0.5,
            viewportYFraction: 0.5,
            affinity: 'center' as const,
        };

        expect(
            resolvePdfNavigationAnchor(
                request({
                    target: {
                        kind: 'page',
                        page: 4,
                        anchor,
                    },
                    source: 'restore',
                }),
                {
                    page: 4,
                    rect: null,
                },
            ),
        ).toEqual(anchor);
    });

    it('rotates bookmark point targets and aligns horizontal destination coordinates when rotated', async () => {
        const rotated90 = await resolvePdfNavigationTarget(
            { kind: 'rect', page: 2, rect: { left: 0.5, top: 0.25, width: 0, height: 0 } },
            null,
            undefined,
            90,
            'bookmark',
        );
        expect(rotated90).toEqual({
            page: 2,
            rect: { left: 0.75, top: 0, width: 0, height: 0 },
            alignHorizontal: 'start',
        });
        expect(resolvePdfNavigationAnchor(request({ source: 'bookmark' }), rotated90)).toEqual({
            page: 2,
            pageXFraction: 0.75,
            pageYFraction: 0,
            viewportXFraction: 0,
            viewportYFraction: 0,
            affinity: 'start',
        });
        expect(
            resolvePdfNavigationAnchor(
                request({ source: 'annotation' }),
                {
                    page: 2,
                    rect: { left: 72 / 612, top: 0.25, width: 0, height: 0 },
                    alignHorizontal: 'start',
                },
                cast({
                    viewportWidth: 800,
                    viewportHeight: 600,
                    pageRects: [
                        { left: 100, top: 0, width: 600, height: 800 },
                        { left: 100, top: 820, width: 600, height: 800 },
                    ],
                }),
            ),
        ).toEqual({
            page: 2,
            pageXFraction: 0.5,
            pageYFraction: 0.25,
            viewportXFraction: 0.5,
            viewportYFraction: 0,
            affinity: 'start',
        });

        const rotated180 = await resolvePdfNavigationTarget(
            { kind: 'rect', page: 2, rect: { left: 0.5, top: 0.25, width: 0, height: 0 } },
            null,
            undefined,
            180,
            'bookmark',
        );
        expect(rotated180).toEqual({
            page: 2,
            rect: { left: 0.5, top: 0.75, width: 0, height: 0 },
        });
    });

    it('resolves the requested duplicate occurrence from its canonical search range', async () => {
        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
        const container = needlePage('first needle ', 'second needle');

        try {
            expect(
                await resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 2,
                    text: 'needle',
                    searchRange: {
                        startOffset: 'first needle '.length + 'second '.length,
                        endOffset: 'first needle '.length + 'second needle'.length,
                    },
                }),
            ).toEqual({
                left: 0.4,
                top: 0.5,
                width: 0.2,
                height: 0.05,
            });
        } finally {
            Range.prototype.getBoundingClientRect = originalGetBoundingClientRect;
        }
    });

    it('navigates to a folded word with its trailing accent drawn as its own span', async () => {
        const { container, spans } = textPage(2, 10, 10, 100, 200, ['ἀγορα', '\u0301']);
        const accent = spans[1]!;

        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
        Range.prototype.getBoundingClientRect = vi.fn(function (this: Range) {
            return cast<DOMRect>({
                left: 30,
                top: 50,
                width: this.endContainer === accent.firstChild ? 40 : 30,
                height: 10,
            });
        });

        try {
            expect(
                await resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 2,
                    text: 'ἀγορά',
                    pageMatchIndex: 0,
                    searchQuery: 'αγορα',
                    expectedPageMatchCount: 1,
                    searchOptions: {
                        matchCase: false,
                        wholeWord: true,
                        useRegex: false,
                    },
                    searchRange: {
                        startOffset: 0,
                        endOffset: 6,
                    },
                }),
            ).toEqual({
                left: 0.2,
                top: 0.2,
                width: 0.4,
                height: 0.05,
            });
        } finally {
            Range.prototype.getBoundingClientRect = originalGetBoundingClientRect;
        }
    });

    it('prefers the page-local occurrence over a drifted identical canonical range', async () => {
        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
        const container = needlePage('first needle ', 'second needle');

        try {
            expect(
                await resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 2,
                    text: 'needle',
                    pageMatchIndex: 1,
                    searchQuery: 'needle',
                    expectedPageMatchCount: 2,
                    searchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: false,
                    },
                    // This canonical range has drifted to the first duplicate.
                    searchRange: {
                        startOffset: 'first '.length,
                        endOffset: 'first needle'.length,
                    },
                }),
            ).toEqual({
                left: 0.4,
                top: 0.5,
                width: 0.2,
                height: 0.05,
            });
        } finally {
            Range.prototype.getBoundingClientRect = originalGetBoundingClientRect;
        }
    });

    it('uses the page-local occurrence when native offsets do not fit the text layer', async () => {
        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
        const container = needlePage('needle first', 'needle second', 'needle third');

        try {
            expect(
                await resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 2,
                    text: 'needle',
                    pageMatchIndex: 1,
                    searchQuery: 'needle',
                    searchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: false,
                    },
                    searchRange: {
                        startOffset: 500,
                        endOffset: 506,
                    },
                }),
            ).toEqual({
                left: 0.4,
                top: 0.5,
                width: 0.2,
                height: 0.05,
            });
        } finally {
            Range.prototype.getBoundingClientRect = originalGetBoundingClientRect;
        }
    });

    it('resolves a hyphenated cross-line match using per-span rects without sweeping across br elements', async () => {
        const { container, line1, line2 } = hyphenatedPage('ускорением');
        Object.defineProperty(container, 'clientWidth', {
            value: 600,
            configurable: true,
        });
        Object.defineProperty(container, 'clientHeight', {
            value: 600,
            configurable: true,
        });

        const originalGetClientRects = Range.prototype.getClientRects;
        Range.prototype.getClientRects = vi.fn(function (this: Range) {
            // Simulate Blink returning a zero-width rect at (0, 0) for an
            // absolutely positioned <br> if a single range crosses lines.
            if (this.startContainer !== this.endContainer) {
                return cast<DOMRectList>([
                    {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 16,
                        width: 0,
                        height: 16,
                    },
                    {
                        left: 420,
                        top: 650,
                        right: 480,
                        bottom: 670,
                        width: 60,
                        height: 20,
                    },
                    {
                        left: 20,
                        top: 680,
                        right: 35,
                        bottom: 700,
                        width: 15,
                        height: 20,
                    },
                ]);
            }
            if (this.startContainer === line1.firstChild) {
                return cast<DOMRectList>([
                    {
                        left: 420,
                        top: 650,
                        right: 480,
                        bottom: 670,
                        width: 60,
                        height: 20,
                    },
                ]);
            }
            if (this.startContainer === line2.firstChild) {
                return cast<DOMRectList>([
                    {
                        left: 20,
                        top: 680,
                        right: 35,
                        bottom: 700,
                        width: 15,
                        height: 20,
                    },
                ]);
            }
            return cast<DOMRectList>([]);
        });

        try {
            const target = {
                kind: 'text-anchor' as const,
                page: 80,
                text: 'корен',
                pageMatchIndex: 0,
                searchQuery: 'корен',
                expectedPageMatchCount: 2,
                searchOptions: {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                },
                // Intentionally drifted canonical range to exercise pageLocalMatch
                // when assembled text joins the hyphenated line break.
                searchRange: {
                    startOffset: 0,
                    endOffset: 5,
                },
            };

            // At normal zoom where both halves fit horizontally, frame the union
            // of line 1 and line 2 without pulling top to 0.
            expect(await resolveTextAnchorRect(container, target)).toEqual({
                left: 0.04,
                top: 0.65,
                width: 0.92,
                height: 0.05,
            });

            // When zoomed tighter than the margin-to-margin wrap width, anchor
            // on the first segment so the match start stays visible.
            Object.defineProperty(container, 'clientWidth', {
                value: 200,
                configurable: true,
            });
            expect(await resolveTextAnchorRect(container, target)).toEqual({
                left: 0.84,
                top: 0.65,
                width: 0.12,
                height: 0.02,
            });
        } finally {
            Range.prototype.getClientRects = originalGetClientRects;
        }
    });

    it('resolves a drifted regex match through the worker match owner using pageMatchIndex even without prefix/suffix', async () => {
        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
        const container = needlePage('item 42 first', 'item 42 second', 'item 42 third');

        try {
            // Reconciles the requested occurrence through the worker match owner even
            // without prefix/suffix context because pageMatchIndex identifies it.
            expect(
                await resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 2,
                    text: 'item 42',
                    pageMatchIndex: 1,
                    searchQuery: 'item\\s+\\d+',
                    searchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: true,
                    },
                    searchRange: {
                        startOffset: 500,
                        endOffset: 507,
                    },
                }),
            ).toEqual({
                left: 0.4,
                top: 0.5,
                width: 0.2,
                height: 0.05,
            });

            // Without pageMatchIndex on a multi-hit page, keep page-level navigation
            // instead of jumping to an arbitrary duplicate.
            expect(
                await resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 2,
                    text: 'item 42',
                    searchQuery: 'item\\s+\\d+',
                    searchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: true,
                    },
                    searchRange: {
                        startOffset: 500,
                        endOffset: 507,
                    },
                }),
            ).toBeNull();
        } finally {
            Range.prototype.getBoundingClientRect = originalGetBoundingClientRect;
        }
    });

    it('resolves anchored regex targets directly through the worker without requiring literal context', async () => {
        const { container } = textPage(4, 0, 0, 500, 1000, ['banana']);

        const originalGetClientRects = Range.prototype.getClientRects;
        Range.prototype.getClientRects = vi.fn(function (this: Range) {
            return cast<DOMRectList>([
                {
                    left: this.startOffset === 3 ? 200 : 100,
                    top: 400,
                    right: this.startOffset === 3 ? 260 : 160,
                    bottom: 420,
                    width: 60,
                    height: 20,
                },
            ]);
        });

        try {
            expect(
                await resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 4,
                    text: 'ana',
                    searchQuery: 'ana$',
                    searchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: true,
                    },
                    searchRange: {
                        startOffset: 0,
                        endOffset: 3,
                    },
                }),
            ).toEqual({
                left: 0.4,
                top: 0.4,
                width: 0.12,
                height: 0.02,
            });
        } finally {
            Range.prototype.getClientRects = originalGetClientRects;
        }
    });

    it('keeps page-level navigation instead of selecting a later hit when the text layer match count disagrees', async () => {
        const { container, textLayer } = textPage(1, 0, 0, 300, 800, ['i', 'n', 'in second', 'in last', 'ski', 'ng', '\u05d0']);

        const selectedTexts: string[] = [];
        const originalGetClientRects = Range.prototype.getClientRects;
        Range.prototype.getClientRects = vi.fn(function (this: Range) {
            const span = this.startContainer.parentElement!;
            selectedTexts.push(span.textContent);
            const siblingIndex = Array.from(span.parentElement?.children ?? []).indexOf(span);
            const top = Math.max(0, siblingIndex) * 100 + 20;
            return cast<DOMRectList>([
                {
                    left: 10,
                    top,
                    right: 45,
                    bottom: top + 12,
                    width: 35,
                    height: 12,
                },
            ]);
        });

        try {
            // Search indexed 3 occurrences ("in", "in second", "in last"), while the
            // text layer separates "i"/"n" (2 hits with inferred spaces) and joins
            // "ski"/"ng" into "sking" (4 hits without inferred spaces).
            const rect = await resolveTextAnchorRect(container, {
                kind: 'text-anchor',
                page: 1,
                text: 'in',
                suffix: ' second',
                pageMatchIndex: 1,
                searchQuery: 'in',
                expectedPageMatchCount: 3,
                searchOptions: {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                },
                searchRange: {
                    startOffset: 3,
                    endOffset: 5,
                },
            });

            expect(selectedTexts).not.toContain('in last');
            expect(rect).toBeNull();

            // On a 2-hit page where only the second hit survives in the separated
            // text layer, clicking hit 1 must also stay null rather than jumping to
            // the lone surviving hit ("in second").
            const twoHitTextLayer = document.createElement('div');
            twoHitTextLayer.className = 'text-layer';
            const twoHitSpans = ['i', 'n', 'in second', 'ski', 'ng', '\u05d0'].map((content) => {
                const span = document.createElement('span');
                span.textContent = content;
                return span;
            });
            twoHitTextLayer.append(...twoHitSpans);
            textLayer.replaceWith(twoHitTextLayer);
            selectedTexts.length = 0;
            const firstHitRect = await resolveTextAnchorRect(container, {
                kind: 'text-anchor',
                page: 1,
                text: 'in',
                suffix: ' in second',
                pageMatchIndex: 0,
                searchQuery: 'in',
                expectedPageMatchCount: 2,
                searchOptions: {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                },
                searchRange: {
                    startOffset: 0,
                    endOffset: 2,
                },
            });

            expect(selectedTexts).not.toContain('in second');
            expect(firstHitRect).toBeNull();
        } finally {
            Range.prototype.getClientRects = originalGetClientRects;
        }
    });
});
