// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { createDocumentViewportWritePort } from '@app/modules/document-viewer/runtime/documentViewportWritePort';

describe('PDF viewport write port ownership tags', () => {
    it('consumes an authority-authored scroll burst and rejects drift as user input', () => {
        const container = {
            scrollLeft: 0,
            scrollTop: 0,
        } as HTMLElement;
        const port = createDocumentViewportWritePort();
        expect(port.getInteractionEpoch()).toBe(0);
        const firstIntent = port.beginIntent('navigation-1');
        port.apply(container, {
            intent: firstIntent,
            reason: 'test',
            top: 120,
        });
        expect(port.consumeAuthorityScroll(container)).toBe(true);
        expect(port.consumeAuthorityScroll(container)).toBe(true);

        const secondIntent = port.beginIntent('navigation-2');
        port.apply(container, {
            intent: secondIntent,
            reason: 'test',
            top: 180,
        });
        container.scrollTop = 181;
        expect(port.consumeAuthorityScroll(container)).toBe(false);
        port.observeUserScroll(container);
        expect(port.getInteractionEpoch()).toBe(1);

        const preWheelIntent = port.beginIntent('pre-wheel-layout-restore');
        port.observeUserInteraction(container);
        expect(port.getInteractionEpoch()).toBe(2);
        expect(port.consumeAuthorityScroll(container)).toBe(false);
        expect(
            port.apply(container, {
                intent: preWheelIntent,
                reason: 'stale-after-wheel',
                top: 220,
            }),
        ).toBe(false);
    });
});

function createScrollContainer() {
    return {
        scrollLeft: 0,
        scrollTop: 0,
    } as HTMLElement;
}

describe('PDF viewport write port source identity', () => {
    it('rejects an intent begun for a source that has since been replaced', () => {
        let source: object | null = { name: 'first' };
        const port = createDocumentViewportWritePort({ readSource: () => source });
        const container = createScrollContainer();
        const beforeSwap = port.beginIntent('restore-before-swap');

        source = { name: 'second' };

        expect(
            port.apply(container, {
                intent: beforeSwap,
                reason: 'restore-before-swap',
                top: 100,
            }),
        ).toBe(false);
        expect(container.scrollTop).toBe(0);
        expect(
            port.apply(container, {
                intent: port.beginIntent('restore-after-swap'),
                reason: 'restore-after-swap',
                top: 120,
            }),
        ).toBe(true);
        expect(container.scrollTop).toBe(120);
    });
});
