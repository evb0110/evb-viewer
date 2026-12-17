// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { readScrollbarGutterThickness } from '@app/modules/document-viewer/public';
import {
    resolveDocumentOpenSurfaceViewportPolicy,
    type IDocumentOpenSurfaceSnapshot,
    type TDocumentOpenSurfacePhase,
} from '@app/modules/document-viewer/public/openSurface';
import { cast } from '@tests/helpers/cast';

const phases: TDocumentOpenSurfacePhase[] = [
    'idle',
    'pending',
    'geometry-committed',
    'canvas-committed',
    'viewport-committed',
    'ready',
    'failed',
];

describe('document viewport scrollbar gutter', () => {
    // With classic scrollbars a gutter on the trailing edge only centred every
    // page half a bar left of the pane's centre (UI-59).
    it.each(phases)('reserves the gutter on both edges while the surface is %s', (phase) => {
        const policy = resolveDocumentOpenSurfaceViewportPolicy(cast<IDocumentOpenSurfaceSnapshot>({ phase, geometry: null }));
        expect(policy.scrollbarGutter).toBe('stable both-edges');
    });

    it('reads one bar from the two gutters a balanced viewport reserves', () => {
        const viewport = document.createElement('div');
        document.body.append(viewport);
        try {
            Object.defineProperties(viewport, {
                offsetWidth: { value: 630 },
                clientWidth: { value: 600 },
            });
            viewport.style.setProperty('scrollbar-gutter', 'stable both-edges');
            expect(readScrollbarGutterThickness(viewport)).toBe(15);
            viewport.style.setProperty('scrollbar-gutter', 'stable');
            expect(readScrollbarGutterThickness(viewport)).toBe(30);
        } finally {
            viewport.remove();
        }
    });
});
