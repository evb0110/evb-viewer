import type {IPdfBookmarkAction} from '@contracts/pdfBookmarkEntry';
import {requirePageIndex} from '@contracts/pageNumbers';
import type {TPageIndex} from '@contracts/pageNumbers';
import {describe, expect, it, vi} from 'vitest';
import {
    navigateToBookmarkDestination,
    resolveBookmarkExternalAction,
} from '@app/modules/pdf-viewer/engine/pdf-outline-navigation/navigateToBookmarkDestination';
import type {IBookmarkItem} from '@app/types/pdfOutline';

function asciiBytes(value: string) {
    return Array.from(new TextEncoder().encode(value));
}

function createUriAction(url: string, encoding: 'literal' | 'hex' = 'literal'): IPdfBookmarkAction {
    return {
        dict: [
            ['S', {name: 'URI'}],
            ['URI', encoding === 'literal' ? {literal: asciiBytes(url)} : {hex: asciiBytes(url)}],
        ],
    };
}

function createGoToRAction(target: string): IPdfBookmarkAction {
    return {
        dict: [
            ['S', {name: 'GoToR'}],
            ['F', {literal: asciiBytes(target)}],
            ['D', [1, {name: 'Fit'}]],
        ],
    };
}

function createLaunchAction(target: string): IPdfBookmarkAction {
    return {
        dict: [
            ['S', {name: 'Launch'}],
            ['F', {dict: [['UF', {literal: asciiBytes(target)}]]}],
        ],
    };
}

function createBookmark(overrides: Partial<IBookmarkItem>): IBookmarkItem {
    return {
        bold: false,
        color: null,
        dest: null,
        id: 'bookmark',
        italic: false,
        items: [],
        pageIndex: null,
        title: 'Bookmark',
        ...overrides,
    };
}

describe('navigateToBookmarkDestination', () => {
    it('emits one unresolved named destination for the authority', () => {
        const emitGoToPage = vi.fn();
        navigateToBookmarkDestination({
            item: createBookmark({
                dest: 'chapter',
                pageIndex: requirePageIndex(4),
            }),
            emitGoToPage,
        });
        expect(emitGoToPage).toHaveBeenCalledOnce();
        expect(emitGoToPage).toHaveBeenCalledWith(5, {
            navigationRequest: {
                target: {
                    kind: 'named-dest',
                    destination: 'chapter',
                },
                alignment: 'page-top',
                readiness: 'page-canvas',
                source: 'bookmark',
                supersession: 'latest-wins',
            },
        });
    });

    it('emits a page target when the bookmark has no named destination', () => {
        const emitGoToPage = vi.fn();
        navigateToBookmarkDestination({
            item: createBookmark({pageIndex: requirePageIndex(6)}),
            emitGoToPage,
        });
        expect(emitGoToPage).toHaveBeenCalledWith(7, {
            navigationRequest: expect.objectContaining({
                target: {
                    kind: 'page',
                    page: 7,
                },
                source: 'bookmark',
            }),
        });
    });

    it('keeps the vertical position of a bookmark that has only a page ratio', () => {
        const emitGoToPage = vi.fn();
        navigateToBookmarkDestination({
            item: createBookmark({
                pageIndex: requirePageIndex(0),
                pageYRatio: 0.25,
            }),
            emitGoToPage,
        });
        expect(emitGoToPage).toHaveBeenCalledWith(1, {
            navigationRequest: expect.objectContaining({
                target: {
                    kind: 'rect',
                    page: 1,
                    rect: {
                        left: 0.5,
                        top: 0.25,
                        width: 0,
                        height: 0,
                    },
                },
                alignment: 'page-top',
                source: 'bookmark',
            }),
        });
    });

    it('does not emit invalid requests', () => {
        const emitGoToPage = vi.fn();
        navigateToBookmarkDestination({
            emitGoToPage,
            // Invalid persisted page indexes are a runtime input case, not a
            // valid page-number fixture.
            item: createBookmark({pageIndex: Number.NaN as TPageIndex}),
        });
        expect(emitGoToPage).not.toHaveBeenCalled();
    });

    it('opens allowed https, http, and mailto URI bookmarks only on explicit user activation', () => {
        const cases = [
            ['https://example.org/reference', 'https://example.org/reference'],
            ['http://example.org/docs', 'http://example.org/docs'],
            ['mailto:reader@example.org', 'mailto:reader@example.org'],
        ] as const;

        for (const [rawUrl, expectedUrl] of cases) {
            const emitGoToPage = vi.fn();
            const openExternalUrl = vi.fn();
            const item = createBookmark({
                originalAction: createUriAction(rawUrl),
            });

            navigateToBookmarkDestination({
                item,
                emitGoToPage,
                isUserActivation: false,
                openExternalUrl,
            });
            expect(openExternalUrl).not.toHaveBeenCalled();

            navigateToBookmarkDestination({
                item,
                emitGoToPage,
                isUserActivation: true,
                openExternalUrl,
            });
            expect(emitGoToPage).not.toHaveBeenCalled();
            expect(openExternalUrl).toHaveBeenCalledOnce();
            expect(openExternalUrl).toHaveBeenCalledWith(expectedUrl);
        }
    });

    it('rejects javascript: and file: URI bookmarks and keeps GoToR and Launch inert', () => {
        const actions: IPdfBookmarkAction[] = [
            createUriAction('javascript:alert(1)'),
            createUriAction('file:///etc/passwd'),
            createGoToRAction('sibling.pdf'),
            createLaunchAction('calculator.exe'),
        ];

        for (const originalAction of actions) {
            const emitGoToPage = vi.fn();
            const openExternalUrl = vi.fn();
            navigateToBookmarkDestination({
                item: createBookmark({originalAction}),
                emitGoToPage,
                isUserActivation: true,
                openExternalUrl,
            });
            expect(emitGoToPage).not.toHaveBeenCalled();
            expect(openExternalUrl).not.toHaveBeenCalled();
        }
    });
});

describe('resolveBookmarkExternalAction', () => {
    it('recognizes explicit URI actions with hex and literal encodings and normalizes URLs', () => {
        expect(resolveBookmarkExternalAction(createUriAction('https://example.org/reference', 'hex'))).toEqual({
            kind: 'uri',
            url: 'https://example.org/reference',
        });
        expect(resolveBookmarkExternalAction(createUriAction('mailto:support@example.org'))).toEqual({
            kind: 'uri',
            url: 'mailto:support@example.org',
        });
    });

    it('rejects disallowed URI schemes', () => {
        expect(resolveBookmarkExternalAction(createUriAction('javascript:alert(1)'))).toBeNull();
        expect(resolveBookmarkExternalAction(createUriAction('file:///tmp/secret.txt'))).toBeNull();
    });

    it('keeps GoToR and Launch distinct from URI while preserving their target names for tooltips', () => {
        expect(resolveBookmarkExternalAction(createGoToRAction('sibling.pdf'))).toEqual({
            kind: 'gotor',
            target: 'sibling.pdf',
        });
        expect(resolveBookmarkExternalAction(createLaunchAction('report.exe'))).toEqual({
            kind: 'launch',
            target: 'report.exe',
        });
        expect(
            resolveBookmarkExternalAction({
                dict: [
                    ['S', {name: 'Launch'}],
                    ['Win', {dict: [['F', {literal: asciiBytes('notepad.exe')}]]}],
                ],
            }),
        ).toEqual({
            kind: 'launch',
            target: 'notepad.exe',
        });
    });
});
