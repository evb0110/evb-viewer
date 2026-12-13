// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { effectScope, nextTick, ref } from 'vue';
import type { IReviewParagraph } from '@app/utils/textReview';
import { useReviewHighlight } from '@app/modules/workspace-shell/composables/useReviewHighlight';

class FakeHighlight extends Set<AbstractRange> {}

let originalHighlight: typeof globalThis.Highlight | undefined;
let originalCss: typeof globalThis.CSS | undefined;
let host: HTMLDivElement | null = null;

function createPageHost(lines: readonly string[]) {
    const root = document.createElement('div');
    const pageContainer = document.createElement('div');
    pageContainer.className = 'page_container';
    pageContainer.dataset.page = '1';
    const textLayer = document.createElement('div');
    textLayer.className = 'text-layer';
    for (const line of lines) {
        const span = document.createElement('span');
        span.textContent = line;
        textLayer.append(span);
    }
    pageContainer.append(textLayer);
    root.append(pageContainer);
    document.body.append(root);
    host = root;
    return root;
}

function reviewParagraph(id: number, text: string): IReviewParagraph {
    return {
        id,
        source: text,
        text,
        direction: 'auto',
    };
}

beforeEach(() => {
    originalHighlight = globalThis.Highlight;
    originalCss = globalThis.CSS;
    Object.defineProperty(globalThis, 'Highlight', {
        configurable: true,
        writable: true,
        value: FakeHighlight,
    });
    Object.defineProperty(globalThis, 'CSS', {
        configurable: true,
        writable: true,
        value: {
            highlights: new Map<string, Set<AbstractRange>>(),
        },
    });
});

afterEach(() => {
    host?.remove();
    host = null;
    if (originalHighlight === undefined) {
        Reflect.deleteProperty(globalThis, 'Highlight');
    } else {
        Object.defineProperty(globalThis, 'Highlight', {
            configurable: true,
            writable: true,
            value: originalHighlight,
        });
    }
    if (originalCss === undefined) {
        Reflect.deleteProperty(globalThis, 'CSS');
    } else {
        Object.defineProperty(globalThis, 'CSS', {
            configurable: true,
            writable: true,
            value: originalCss,
        });
    }
});

describe('useReviewHighlight', () => {
    it('adds no highlight while selected is null and removes it when cleared', async () => {
        const root = createPageHost(['First paragraph text', 'Second paragraph text']);
        const page = ref(1);
        const paragraphs = [reviewParagraph(0, 'First paragraph text'), reviewParagraph(1, 'Second paragraph text')];
        const selected = ref<number | null>(null);
        const scope = effectScope();

        scope.run(() => {
            useReviewHighlight(
                () => root,
                page,
                () => paragraphs,
                selected,
            );
        });
        await nextTick();
        expect(CSS.highlights.get('review-paragraph')).toBeUndefined();

        selected.value = 0;
        await nextTick();
        const firstHighlight = CSS.highlights.get('review-paragraph');
        expect(firstHighlight?.size).toBe(1);
        const [firstRange] = Array.from(firstHighlight ?? []);
        expect(firstRange?.toString()).toBe('First paragraph text');

        selected.value = 1;
        await nextTick();
        const secondHighlight = CSS.highlights.get('review-paragraph');
        expect(secondHighlight?.size).toBe(1);
        const [secondRange] = Array.from(secondHighlight ?? []);
        expect(secondRange?.toString()).toBe('Second paragraph text');

        selected.value = null;
        await nextTick();
        expect(CSS.highlights.has('review-paragraph')).toBe(false);

        selected.value = 0;
        await nextTick();
        expect(CSS.highlights.get('review-paragraph')?.size).toBe(1);

        scope.stop();
        expect(CSS.highlights.has('review-paragraph')).toBe(false);
    });
});
