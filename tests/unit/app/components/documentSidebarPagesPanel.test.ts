// @vitest-environment happy-dom

import { readFileSync } from 'node:fs';
import { createApp, h } from 'vue';
import { describe, expect, it, onTestFinished } from 'vitest';
import DocumentSidebarPagesPanel from '@app/components/document-viewer/DocumentSidebarPagesPanel.vue';

describe('DocumentSidebarPagesPanel', () => {
    it('places the footer after the thumbnail rail and lets the rail shrink to zero in short panes', () => {
        const host = document.createElement('div');
        const app = createApp({
            render: () =>
                h(
                    DocumentSidebarPagesPanel,
                    { acceptsExternalPdfDrop: true },
                    {
                        default: () => h('div', { class: 'rail-stub' }, 'Rail'),
                        footer: () => h('div', { class: 'footer-stub' }, 'Selection actions'),
                    },
                ),
        });
        app.mount(host);
        onTestFinished(() => app.unmount());

        const panel = host.querySelector('[data-document-sidebar-pages-panel]')!;
        expect(panel.children).toHaveLength(2);
        expect(panel.children[0]?.classList.contains('document-sidebar-pages-panel__rail')).toBe(true);
        expect(panel.children[1]?.classList.contains('footer-stub')).toBe(true);

        const source = readFileSync('app/components/document-viewer/DocumentSidebarPagesPanel.vue', 'utf8');
        expect(source).toMatch(/\.document-sidebar-pages-panel__rail \{[^}]*flex: 1 1 0;[^}]*min-height: 0;/u);
    });
});
