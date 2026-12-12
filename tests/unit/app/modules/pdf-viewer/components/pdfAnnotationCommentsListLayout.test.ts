// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { nextTick } from 'vue';
import type { IAnnotationCommentSummary } from '@app/types/annotations';
import { resolveAnnotationCommentRowMetrics } from '@app/modules/pdf-viewer/engine/pdfAnnotationCommentRowMetrics';
import { BASE_ROOT_FONT_SIZE_PX } from '@app/utils/rootFontSize';
import { requireEpochMs } from '@contracts/timestamps';
import {
    applyUiScale,
    mountAnnotationCommentsList,
    readRows,
    readWrapper,
    unmountAnnotationCommentsLists,
} from '@tests/helpers/pdfAnnotationCommentsListHarness';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));

/** happy-dom never calls ResizeObserver back; this one is called by hand. */
const resizeCallbacks = new Set<() => void>();
class ResizeObserverStub implements ResizeObserver {
    private readonly targets = new Set<Element>();
    private readonly notify: () => void;
    constructor(callback: ResizeObserverCallback) {
        this.notify = () =>
            callback(
                [...this.targets].map((target) => {
                    const size = {
                        inlineSize: target.clientWidth,
                        blockSize: target.clientHeight,
                    };
                    return {
                        target,
                        contentRect: new DOMRect(0, 0, size.inlineSize, size.blockSize),
                        contentBoxSize: [size],
                        borderBoxSize: [size],
                        devicePixelContentBoxSize: [size],
                    };
                }),
                this,
            );
    }
    observe(target: Element) {
        this.targets.add(target);
        resizeCallbacks.add(this.notify);
    }
    unobserve(target: Element) {
        this.targets.delete(target);
    }
    disconnect() {
        resizeCallbacks.delete(this.notify);
    }
}

/**
 * Stands in for layout: a reply wraps by the list's width and the glyph width,
 * which follows the UI scale. Rows report the height drawn inline on them.
 */
const REPLY_TOP_PX = 96;
const REPLY_LINE_PX = 20;
const CJK_GLYPH_PX = 14;
let listWidthPx = 220;

function wrappedReplyLines(text: string) {
    const glyphPx = CJK_GLYPH_PX * (Number.parseFloat(document.documentElement.style.fontSize) / BASE_ROOT_FONT_SIZE_PX || 1);
    return Math.ceil((Array.from(text).length * glyphPx) / listWidthPx);
}

function stubLayout() {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
        if (this.classList.contains('note-item')) {
            return new DOMRect(0, 0, listWidthPx, Number.parseFloat(this.style.height) || 0);
        }
        if (this.classList.contains('note-item-replies')) {
            const lines = [...this.querySelectorAll('.note-item-reply-text')].reduce(
                (total, reply) => total + wrappedReplyLines(reply.textContent?.trim() ?? ''),
                0,
            );
            return new DOMRect(0, REPLY_TOP_PX, listWidthPx, lines * REPLY_LINE_PX);
        }
        return new DOMRect();
    });
}

async function resizeList(container: HTMLElement, widthPx: number) {
    listWidthPx = widthPx;
    Object.defineProperty(container, 'clientWidth', {
        configurable: true,
        value: widthPx,
    });
    for (const notify of resizeCallbacks) {
        notify();
    }
    await nextTick();
    await nextTick();
}

const LONG_CJK_REPLY = '注釈の返信は長い文章になることがあり、狭いサイドバーでは何行にも折り返されます。'.repeat(2);

function noteWithReply(contents: string): IAnnotationCommentSummary {
    return {
        annotationId: '12 0 R',
        author: 'Document author',
        color: null,
        hasNote: true,
        id: '12R0',
        modifiedAt: requireEpochMs(1_700_000_000_001),
        pageIndex: 0,
        pageNumber: 1,
        replies: [
            {
                author: 'Reviewer',
                contents,
                createdAt: null,
                generationNumber: 0,
                modifiedAt: null,
                objectNumber: 13,
            },
        ],
        source: 'pdf',
        stableKey: 'ann:0:12R0',
        subtype: 'Text',
        text: 'Original foreign note',
        uid: null,
    };
}

function expectedRowHeight(contents: string) {
    return REPLY_TOP_PX + wrappedReplyLines(contents) * REPLY_LINE_PX;
}

const originalResizeObserver = globalThis.ResizeObserver;

beforeEach(() => {
    globalThis.ResizeObserver = ResizeObserverStub;
    listWidthPx = 220;
    stubLayout();
});

afterEach(() => {
    unmountAnnotationCommentsLists();
    globalThis.ResizeObserver = originalResizeObserver;
    resizeCallbacks.clear();
    vi.restoreAllMocks();
});

describe('annotation comment reply cards', () => {
    it('sizes a long CJK reply card to its measured wrap at narrow and wide sidebars', async () => {
        const estimate = resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX, [{ contents: LONG_CJK_REPLY }]);
        const { container, host } = mountAnnotationCommentsList({ comments: [noteWithReply(LONG_CJK_REPLY)] });

        await resizeList(container, 220);
        const narrow = readRows(host)[0]!;
        // The 42-characters-a-line estimate reserved too little: the last
        // lines were clipped by the row with no cue.
        expect(expectedRowHeight(LONG_CJK_REPLY)).toBeGreaterThan(estimate.rowHeightPx);
        expect(narrow.heightPx).toBe(expectedRowHeight(LONG_CJK_REPLY));
        // The virtual list scrolls by the same measured stride.
        expect(readWrapper(host).heightPx).toBe(narrow.heightPx + narrow.gapPx);

        await resizeList(container, 520);
        const wide = readRows(host)[0]!;
        expect(wide.heightPx).toBe(expectedRowHeight(LONG_CJK_REPLY));
        expect(wide.heightPx).toBeLessThan(narrow.heightPx);
        expect(readWrapper(host).heightPx).toBe(wide.heightPx + wide.gapPx);
    });

    it('measures again when the reply text or the UI scale changes', async () => {
        const { container, host, setComments } = mountAnnotationCommentsList({ comments: [noteWithReply(LONG_CJK_REPLY)] });
        await resizeList(container, 220);

        const longer = `${LONG_CJK_REPLY}${LONG_CJK_REPLY}`;
        await setComments([noteWithReply(longer)]);
        await vi.waitFor(() => expect(readRows(host)[0]?.heightPx).toBe(expectedRowHeight(longer)));

        const unscaledHeightPx = expectedRowHeight(longer);
        applyUiScale(1.25);
        // Larger glyphs wrap the same reply onto more lines.
        expect(expectedRowHeight(longer)).toBeGreaterThan(unscaledHeightPx);
        await vi.waitFor(() => expect(readRows(host)[0]?.heightPx).toBe(expectedRowHeight(longer)));
    });
});

describe('annotation comment search', () => {
    it('opens a new query at its first match instead of the old scroll offset', async () => {
        const { container, host, scrollTo } = mountAnnotationCommentsList();
        const { rowStridePx } = resolveAnnotationCommentRowMetrics(BASE_ROOT_FONT_SIZE_PX);
        await scrollTo(9 * rowStridePx);
        expect(readWrapper(host).marginTopPx).toBeGreaterThan(0);

        host.querySelector<HTMLButtonElement>('.notes-header-btn')?.click();
        await nextTick();
        await nextTick();
        const input = host.querySelector<HTMLInputElement>('.notes-search input, input.notes-search, input');
        expect(input).not.toBeNull();
        input!.value = 'body 2';
        input!.dispatchEvent(new Event('input'));
        await nextTick();
        await nextTick();

        expect(container.scrollTop).toBe(0);
        expect(readWrapper(host).marginTopPx).toBe(0);
        // "body 2" matches comments 2 and 20 to 23; the first is on page 3.
        expect(readRows(host)[0]?.pageLabel).toBe('annotations.page 3');
    });
});
