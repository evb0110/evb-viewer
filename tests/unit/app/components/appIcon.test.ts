// @vitest-environment happy-dom

import { afterEach, describe, expect, it } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { createAppIcon, resolveBundledIconName } from '../../../../packages/icons/createAppIcon';
import { buildIconBundle } from '../../../../packages/icons/iconBundle';

const TEST_BUNDLE = buildIconBundle(process.cwd(), {
    icons: ['circle-flags:gb', 'circle-flags:ru', 'ph:check'],
});
const AppIcon = createAppIcon(TEST_BUNDLE);

describe('AppIcon', () => {
    let cleanup: (() => void) | null = null;

    afterEach(() => {
        cleanup?.();
        cleanup = null;
    });

    it('renders two icons with internal SVG IDs on the same page without ID collisions or re-render churn', async () => {
        const tick = ref(0);
        const Host = defineComponent({
            setup() {
                return () =>
                    h('div', { 'data-tick': tick.value }, [
                        h(AppIcon, { name: 'i-circle-flags-gb', 'aria-label': 'English' }),
                        h(AppIcon, { name: 'i-circle-flags-ru', class: 'extra-flag' }),
                        h(AppIcon, { name: 'ph:check', mode: 'svg' }),
                    ]);
            },
        });

        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(Host);
        app.mount(host);
        cleanup = () => {
            app.unmount();
            host.remove();
        };

        const svgs = [...host.querySelectorAll('svg')];
        expect(svgs).toHaveLength(3);

        // Accessible labelling and decorative default.
        expect(svgs[0]?.getAttribute('role')).toBe('img');
        expect(svgs[0]?.getAttribute('aria-label')).toBe('English');
        expect(svgs[0]?.hasAttribute('aria-hidden')).toBe(false);
        expect(svgs[1]?.getAttribute('aria-hidden')).toBe('true');
        expect(svgs[1]?.classList.contains('extra-flag')).toBe(true);
        expect(svgs[2]?.classList.contains('iconify--block')).toBe(true);

        const gbMaskId = svgs[0]?.querySelector('mask')?.getAttribute('id');
        const ruMaskId = svgs[1]?.querySelector('mask')?.getAttribute('id');
        expect(gbMaskId).toBeTruthy();
        expect(ruMaskId).toBeTruthy();
        expect(gbMaskId).not.toBe(ruMaskId);
        expect(svgs[0]?.querySelector('g')?.getAttribute('mask')).toBe(`url(#${gbMaskId})`);
        expect(svgs[1]?.querySelector('g')?.getAttribute('mask')).toBe(`url(#${ruMaskId})`);

        // Re-rendering keeps identical IDs instead of regenerating innerHTML.
        tick.value += 1;
        await nextTick();
        expect(svgs[0]?.querySelector('mask')?.getAttribute('id')).toBe(gbMaskId);
        expect(svgs[1]?.querySelector('mask')?.getAttribute('id')).toBe(ruMaskId);
    });

    it('resolves multi-hyphen icon prefixes to bundle keys', () => {
        expect(resolveBundledIconName('i-circle-flags-gb')).toBe('circle-flags:gb');
        expect(resolveBundledIconName('i-simple-icons-github')).toBe('simple-icons:github');
        expect(resolveBundledIconName('i-ph-caret-right')).toBe('ph:caret-right');
        expect(resolveBundledIconName('evb:file-type-pdf')).toBe('evb:file-type-pdf');
    });
});
