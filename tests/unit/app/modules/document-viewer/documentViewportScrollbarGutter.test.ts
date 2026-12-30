// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { readScrollbarGutterThickness } from '@app/modules/document-viewer/public';
import {
    createDocumentOpenSurfaceSession,
    resolveDocumentOpenSurfaceViewportPolicy,
} from '@app/modules/document-viewer/public/openSurface';

describe('document viewport scrollbar gutter', () => {
    // With classic scrollbars a gutter on the trailing edge only centred every
    // page half a bar left of the pane's centre (UI-59).
    it('reads one bar from the two gutters a balanced viewport reserves', () => {
        const viewport = document.createElement('div');
        document.body.append(viewport);
        try {
            Object.defineProperties(viewport, {
                offsetWidth: { value: 630 },
                clientWidth: { value: 600 },
            });
            const surface = createDocumentOpenSurfaceSession();
            const thickness = () => {
                const policy = resolveDocumentOpenSurfaceViewportPolicy(surface.snapshot.value);
                viewport.style.setProperty('scrollbar-gutter', policy.scrollbarGutter);
                return readScrollbarGutterThickness(viewport);
            };
            expect(thickness()).toBe(15);
            surface.begin({ documentId: 'doc', documentRevision: 'first' });
            expect(thickness()).toBe(15);

            viewport.style.setProperty('scrollbar-gutter', 'stable');
            expect(readScrollbarGutterThickness(viewport)).toBe(30);
        } finally {
            viewport.remove();
        }
    });
});
