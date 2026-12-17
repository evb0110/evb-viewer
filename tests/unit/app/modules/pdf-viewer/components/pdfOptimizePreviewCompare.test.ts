// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { LOCALE_MESSAGES } from '@i18n-app';
import { formatTranslationLeaf, getNestedTranslationLeaf } from '@i18n-core';
import PdfOptimizePreviewCompare from '@app/modules/pdf-viewer/components/PdfOptimizePreviewCompare.vue';
import type { IPdfOptimizeDraft } from '@app/types/pdfOptimizeDraft';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, string | number>) => {
            const leaf = getNestedTranslationLeaf(LOCALE_MESSAGES.en, key);
            if (leaf === null) {
                throw new Error(`Unknown i18n key in test: "${key}"`);
            }
            return formatTranslationLeaf(leaf, params, 'en');
        },
        locale: ref('en'),
    }),
}));

const activeUnmounts = new Set<() => void>();

function mountPreview(draft: IPdfOptimizeDraft) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () => h(PdfOptimizePreviewCompare, { draft }),
        }),
    );
    app.component('AppIcon', defineComponent({ setup: () => () => null }));
    app.component('AppSelect', defineComponent({ setup: () => () => null }));
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return { host };
}

function byTestId<TElement extends HTMLElement = HTMLElement>(host: HTMLElement, testId: string) {
    return host.querySelector<TElement>(`[data-testid="${testId}"]`);
}

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

describe('PdfOptimizePreviewCompare', () => {
    it('switches layout, before/after side, and zoom through AppSegmentedControl with roving radio keyboard semantics', async () => {
        const draft: IPdfOptimizeDraft = {
            pageNumber: 2,
            status: 'ready',
            frame: {
                sample: { pageNumber: 2, width: 200, height: 300, dpi: 96, png: new Uint8Array([1]) },
                jpeg: new Uint8Array([2]),
            },
        };
        const { host } = mountPreview(draft);
        await nextTick();

        const sideBySide = byTestId<HTMLButtonElement>(host, 'optimize-pdf-preview-layout-sideBySide')!;
        const beforeAfter = byTestId<HTMLButtonElement>(host, 'optimize-pdf-preview-layout-beforeAfter')!;
        expect(sideBySide.getAttribute('role')).toBe('radio');
        expect(sideBySide.getAttribute('aria-checked')).toBe('true');
        expect(byTestId(host, 'optimize-pdf-preview-before')).not.toBeNull();
        expect(byTestId(host, 'optimize-pdf-preview-after')).not.toBeNull();
        expect(byTestId(host, 'optimize-pdf-preview-side-before')).toBeNull();

        sideBySide.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
        await nextTick();
        expect(beforeAfter.getAttribute('aria-checked')).toBe('true');
        expect(byTestId(host, 'optimize-pdf-preview-before')).toBeNull();
        expect(byTestId(host, 'optimize-pdf-preview-after')).not.toBeNull();

        const sideBefore = byTestId<HTMLButtonElement>(host, 'optimize-pdf-preview-side-before')!;
        const sideAfter = byTestId<HTMLButtonElement>(host, 'optimize-pdf-preview-side-after')!;
        expect(sideAfter.getAttribute('role')).toBe('radio');
        expect(sideAfter.getAttribute('aria-checked')).toBe('true');

        sideBefore.click();
        await nextTick();
        expect(sideBefore.getAttribute('aria-checked')).toBe('true');
        expect(byTestId(host, 'optimize-pdf-preview-before')).not.toBeNull();
        expect(byTestId(host, 'optimize-pdf-preview-after')).toBeNull();

        const zoomActual = byTestId<HTMLButtonElement>(host, 'optimize-pdf-preview-zoom-actual')!;
        expect(zoomActual.getAttribute('role')).toBe('radio');
        zoomActual.click();
        await nextTick();
        expect(zoomActual.getAttribute('aria-checked')).toBe('true');
        expect(byTestId(host, 'optimize-pdf-preview-before')!.classList.contains('optimize-preview-image-actual')).toBe(true);
    });
});
