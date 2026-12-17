// @vitest-environment happy-dom

import { readFileSync } from 'node:fs';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { expect, it, onTestFinished } from 'vitest';
import PdfPageDropdown from '@app/modules/pdf-viewer/components/PdfPageDropdown.vue';
import PdfOpenBatchProgress from '@app/modules/pdf-viewer/components/PdfOpenBatchProgress.vue';
import { createPageLabelModel } from '@app/modules/document-viewer/pageLabels';

function mount(render: () => ReturnType<typeof h>) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({ render });
    app.component(
        'AppTooltip',
        defineComponent({
            inheritAttrs: false,
            setup:
                (_, { slots }) =>
                () =>
                    slots.default?.(),
        }),
    );
    app.component('UIcon', { setup: () => () => h('span') });
    app.component('UProgress', { setup: () => () => h('progress') });
    app.component(
        'UButton',
        defineComponent({
            props: { label: String, icon: String, loading: Boolean },
            setup: (props) => () => h('button', [props.icon ? h('span', { 'data-icon-slot': '' }) : null, props.label]),
        }),
    );
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

it('keeps the page field through loading, a long logical label, and editing', async () => {
    const open = ref(false);
    const totalPages = ref(0);
    const pages: number[] = [];
    const pageLabels = createPageLabelModel(1200, [{ startPage: 1, style: 'D', prefix: 'Appendix-', startNumber: 1 }]);
    const host = mount(() =>
        h(PdfPageDropdown, {
            modelValue: 450,
            open: open.value,
            pageLabels,
            totalPages: totalPages.value,
            viewMode: 'single',
            'onUpdate:open': (value: boolean) => {
                open.value = value;
            },
            onGoToPage: (page: number) => pages.push(page),
        }),
    );
    const field = () => host.querySelector<HTMLElement>('.page-controls-display');
    expect(field()?.getAttribute('aria-busy')).toBe('true');

    totalPages.value = 1200;
    await nextTick();
    expect(host.querySelector('.page-controls-compact')?.textContent).toBe('450');
    expect(field()?.getAttribute('aria-label')).toBe('Appendix-450 (450) / 1200');
    expect(field()?.title).toBe('Appendix-450 (450) / 1200');
    expect(field()?.style.getPropertyValue('--page-current-width-ch')).toBe('20ch');
    expect(field()?.style.getPropertyValue('--page-total-width-ch')).toBe('4ch');
    field()?.click();
    await nextTick();
    const input = field()?.querySelector('input');
    expect(input?.value).toBe('Appendix-450');
    expect(field()?.querySelector('.page-controls-current-secondary')).toBeNull();
    expect(field()?.style.inlineSize).toBe('');
    expect(field()?.style.getPropertyValue('--page-current-width-ch')).toBe('20ch');
    expect(field()?.style.getPropertyValue('--page-total-width-ch')).toBe('4ch');
    if (input) {
        input.value = 'Appendix-451';
        input.dispatchEvent(new Event('input'));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
    }
    expect(pages).toEqual([451]);
});

it('reserves the ETA and primary icon slots before either becomes active', async () => {
    const loading = ref(false);
    const etaText = ref<string | null>(null);
    const host = mount(() =>
        h(PdfOpenBatchProgress, {
            title: 'Downloading file',
            primaryActionLabel: 'Open in Chrome',
            primaryActionLoading: loading.value,
            secondaryActionLabel: 'Cancel',
            etaText: etaText.value,
        }),
    );
    const eta = host.querySelector('.batch-progress-eta');
    const primaryAction = host.querySelector('button');
    expect(eta?.getAttribute('aria-hidden')).toBe('true');
    expect(primaryAction?.querySelector('[data-icon-slot]')).not.toBeNull();

    loading.value = true;
    etaText.value = '8 seconds remaining';
    await nextTick();
    expect(eta?.textContent?.trim()).toBe('8 seconds remaining');
    expect(eta?.hasAttribute('aria-hidden')).toBe(false);
    expect(primaryAction?.disabled).toBe(true);
    expect(primaryAction?.querySelector('[data-icon-slot]')).not.toBeNull();
});

// The unit DOM does not lay out grids or evaluate viewport and container queries.
it('expands the page field for document labels instead of truncating page numbers', () => {
    const dropdown = readFileSync('app/modules/pdf-viewer/components/PdfPageDropdown.vue', 'utf8');
    const toolbar = readFileSync('app/modules/pdf-viewer/components/PdfToolbar.vue', 'utf8');
    expect(dropdown).toMatch(/\.page-controls-display \{[^}]*min-inline-size: var\(--pdf-toolbar-page-field-width\);/u);
    expect(dropdown).toMatch(/\.page-controls-display \{[^}]*inline-size: max-content;/u);
    expect(dropdown).toMatch(/\.page-controls-display \{[^}]*font-size: var\(--app-text-size-body\);/u);
    expect(dropdown).not.toMatch(/text-overflow: ellipsis/u);
    expect(toolbar).toMatch(/\.toolbar-center \{\s*--pdf-toolbar-page-field-width: 8rem;/u);
    expect(toolbar).toMatch(/@container \(max-width: 520px\) \{\s*\.toolbar-center \{\s*--pdf-toolbar-page-field-width: 4\.5rem;/u);
});

it('reserves time before actions in both Start recent-file layouts', () => {
    const source = readFileSync('app/modules/pdf-viewer/components/StartRecentFiles.vue', 'utf8');
    const tableTracks = source.matchAll(/\.recent-table(?:--compact)? \{[^}]*grid-template-columns: ([^;]+);/gu);
    expect(Array.from(tableTracks, ([, tracks]) => tracks)).toEqual([
        'minmax(0, 1.75fr) minmax(0, 1fr) var(--app-start-table-time-width) var(--recent-actions-width)',
        'minmax(0, 1fr) var(--app-start-table-time-width) var(--recent-actions-width)',
        'minmax(0, 1fr) var(--recent-actions-width)',
    ]);
});

it('bounds the compact app menu panel independently of the current submenu content', () => {
    const source = readFileSync('app/components/toolbar/ToolbarAppMenu.vue', 'utf8');
    expect(source).toMatch(
        /@media \(max-width: 640px\), \(pointer: coarse\) and \(max-height: 500px\) \{\s*:global\(html\[data-shell-runtime=\x27browser\x27\] \.app-menu\.toolbar-menu-panel\) \{\s*inline-size: min\([^;]+;/u,
    );
    expect(source).toMatch(
        /(?::global\()?\.app-menu \.app-menu-label\)? \{\s*overflow: hidden;\s*text-overflow: ellipsis;\s*white-space: nowrap;/u,
    );
});

it('shows a loading spinner instead of swapping the DOCX export toolbar button to a stop icon', () => {
    const toolbar = readFileSync('app/modules/pdf-viewer/components/PdfToolbar.vue', 'utf8');
    const block = toolbar.match(/class="toolbar-action toolbar-action--export-docx"[\s\S]*?<\/div>/u)?.[0] ?? '';
    expect(block).toContain(':icon="getReaderCommandToolbarIcon(\'export-docx\')"');
    expect(block).toContain(':loading="isExportingDocx"');
    expect(block).not.toContain('ph:stop');
});
