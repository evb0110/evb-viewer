// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick } from 'vue';
import PdfRegionSnipOverlay from '@app/modules/pdf-viewer/components/PdfRegionSnipOverlay.vue';
import { SNIP_BADGE_EDGE_MARGIN_PX } from '@app/modules/pdf-viewer/engine/pdf-region-capture/clampSnipBadgeCenterX';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const OVERLAY_WIDTH_PX = 400;
const BADGE_WIDTH_PX = 120;

afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
});

describe('PdfRegionSnipOverlay Copied badge', () => {
    // A selection ending at the pane's right edge centred the badge 2 px
    // inside it, so half the badge was clipped by the overlay.
    it('keeps the whole measured badge inside the overlay at its edge', async () => {
        vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockImplementation(function (this: HTMLElement) {
            return this.classList.contains('snip-badge') ? BADGE_WIDTH_PX : 0;
        });
        vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockImplementation(function (this: HTMLElement) {
            return this.classList.contains('snip-overlay') ? OVERLAY_WIDTH_PX : 0;
        });
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(PdfRegionSnipOverlay, {
                        active: false,
                        selectionRect: null,
                        hintLabel: '',
                        flashRect: null,
                        badgePosition: {
                            x: OVERLAY_WIDTH_PX - 2,
                            y: 40,
                        },
                        copiedLabel: 'Copied',
                    }),
            }),
        );
        app.component('AppButton', defineComponent({ setup: () => () => h('button') }));
        app.mount(host);
        try {
            await nextTick();
            await nextTick();
            const badge = host.querySelector<HTMLElement>('.snip-badge')!;
            const centerX = Number.parseFloat(badge.style.left);
            expect(centerX - BADGE_WIDTH_PX / 2).toBeGreaterThanOrEqual(SNIP_BADGE_EDGE_MARGIN_PX);
            expect(centerX + BADGE_WIDTH_PX / 2).toBeLessThanOrEqual(OVERLAY_WIDTH_PX - SNIP_BADGE_EDGE_MARGIN_PX);
        } finally {
            app.unmount();
        }
    });
});
