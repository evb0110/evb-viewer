// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { cast } from '@tests/helpers/cast';
import { resolvePdfNavigationAnchor, resolveTextAnchorRect } from '@app/modules/pdf-viewer/runtime/viewport/pdfNavigationRequestResolver';
import type { IDocumentNavigationRequest } from '@app/modules/document-viewer/public/navigation';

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

    it('resolves the requested duplicate occurrence from its canonical search range', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '2';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 10,
                top: 10,
                width: 100,
                height: 200,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const first = document.createElement('span');
        first.textContent = 'first needle ';
        const second = document.createElement('span');
        second.textContent = 'second needle';
        textLayer.append(first, second);
        page.append(textLayer);
        const container = document.createElement('div');
        container.append(page);

        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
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

        try {
            expect(
                resolveTextAnchorRect(container, {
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

    it('navigates to a folded word with its trailing accent drawn as its own span', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '2';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 10,
                top: 10,
                width: 100,
                height: 200,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const word = document.createElement('span');
        word.textContent = 'ἀγορα';
        const accent = document.createElement('span');
        accent.textContent = '\u0301';
        textLayer.append(word, accent);
        page.append(textLayer);
        const container = document.createElement('div');
        container.append(page);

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
                resolveTextAnchorRect(container, {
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

    it('prefers the page-local occurrence over a drifted identical canonical range', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '2';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 10,
                top: 10,
                width: 100,
                height: 200,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const first = document.createElement('span');
        first.textContent = 'first needle ';
        const second = document.createElement('span');
        second.textContent = 'second needle';
        textLayer.append(first, second);
        page.append(textLayer);
        const container = document.createElement('div');
        container.append(page);

        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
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

        try {
            expect(
                resolveTextAnchorRect(container, {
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

    it('uses the page-local occurrence when native offsets do not fit the text layer', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '2';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 10,
                top: 10,
                width: 100,
                height: 200,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const first = document.createElement('span');
        first.textContent = 'needle first';
        const second = document.createElement('span');
        second.textContent = 'needle second';
        const third = document.createElement('span');
        third.textContent = 'needle third';
        textLayer.append(first, second, third);
        page.append(textLayer);
        const container = document.createElement('div');
        container.append(page);

        const originalGetBoundingClientRect = Range.prototype.getBoundingClientRect;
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

        try {
            expect(
                resolveTextAnchorRect(container, {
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

    it('resolves a hyphenated cross-line match using per-span rects without sweeping across br elements', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '80';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 0,
                top: 0,
                width: 500,
                height: 1000,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const line1 = document.createElement('span');
        line1.textContent = 'относительным ускоре-';
        const lineBreak = document.createElement('br');
        lineBreak.setAttribute('role', 'presentation');
        const line2 = document.createElement('span');
        line2.textContent = 'ниями, а слагаемое';
        const line3 = document.createElement('span');
        line3.textContent = 'ускорением';
        textLayer.append(line1, lineBreak, line2, line3);
        page.append(textLayer);
        const container = document.createElement('div');
        Object.defineProperty(container, 'clientWidth', {
            value: 600,
            configurable: true,
        });
        Object.defineProperty(container, 'clientHeight', {
            value: 600,
            configurable: true,
        });
        container.append(page);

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
            expect(resolveTextAnchorRect(container, target)).toEqual({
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
            expect(resolveTextAnchorRect(container, target)).toEqual({
                left: 0.84,
                top: 0.65,
                width: 0.12,
                height: 0.02,
            });
        } finally {
            Range.prototype.getClientRects = originalGetClientRects;
        }
    });

    it('resolves a regex match across a hyphenated line break even when canonical offsets drifted', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '80';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 0,
                top: 0,
                width: 500,
                height: 1000,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const line1 = document.createElement('span');
        line1.textContent = 'относительным ускоре-';
        const lineBreak = document.createElement('br');
        lineBreak.setAttribute('role', 'presentation');
        const line2 = document.createElement('span');
        line2.textContent = 'ниями, а слагаемое';
        const line3 = document.createElement('span');
        line3.textContent = 'абсолютное ускорение';
        textLayer.append(line1, lineBreak, line2, line3);
        page.append(textLayer);
        const container = document.createElement('div');
        container.append(page);

        const originalGetClientRects = Range.prototype.getClientRects;
        Range.prototype.getClientRects = vi.fn(function (this: Range) {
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
            if (this.startContainer === line3.firstChild) {
                return cast<DOMRectList>([
                    {
                        left: 100,
                        top: 740,
                        right: 160,
                        bottom: 760,
                        width: 60,
                        height: 20,
                    },
                ]);
            }
            return cast<DOMRectList>([]);
        });

        try {
            // Two occurrences of "корен" on the page, disambiguated by prefix/suffix.
            expect(
                resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 80,
                    text: 'корен',
                    prefix: 'относительным ус',
                    suffix: 'иями, а слагаемое',
                    pageMatchIndex: 0,
                    searchQuery: 'корен',
                    searchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: true,
                    },
                    searchRange: {
                        startOffset: 0,
                        endOffset: 5,
                    },
                }),
            ).toEqual({
                left: 0.04,
                top: 0.65,
                width: 0.92,
                height: 0.05,
            });

            // Without disambiguating context on duplicate regex matches, keep
            // page-level navigation instead of jumping to an arbitrary match.
            expect(
                resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 80,
                    text: 'корен',
                    pageMatchIndex: 0,
                    searchQuery: 'корен',
                    searchOptions: {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: true,
                    },
                    searchRange: {
                        startOffset: 0,
                        endOffset: 5,
                    },
                }),
            ).toBeNull();
        } finally {
            Range.prototype.getClientRects = originalGetClientRects;
        }
    });

    it('disambiguates overlapping literal candidates for drifted regex targets using context', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '4';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 0,
                top: 0,
                width: 500,
                height: 1000,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const word = document.createElement('span');
        word.textContent = 'banana';
        textLayer.append(word);
        page.append(textLayer);
        const container = document.createElement('div');
        container.append(page);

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
                resolveTextAnchorRect(container, {
                    kind: 'text-anchor',
                    page: 4,
                    text: 'ana',
                    prefix: 'ban',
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

            expect(
                resolveTextAnchorRect(container, {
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
            ).toBeNull();
        } finally {
            Range.prototype.getClientRects = originalGetClientRects;
        }
    });

    it('keeps page-level navigation instead of selecting a later hit when the text layer match count disagrees', () => {
        const page = document.createElement('div');
        page.className = 'page_container';
        page.dataset.page = '1';
        page.getBoundingClientRect = () =>
            cast<DOMRect>({
                left: 0,
                top: 0,
                width: 300,
                height: 800,
            });

        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const spans = ['i', 'n', 'in second', 'in last', 'ski', 'ng', '\u05d0'].map((content) => {
            const span = document.createElement('span');
            span.textContent = content;
            return span;
        });
        textLayer.append(...spans);
        page.append(textLayer);
        const container = document.createElement('div');
        container.append(page);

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
            const rect = resolveTextAnchorRect(container, {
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
            const firstHitRect = resolveTextAnchorRect(container, {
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
