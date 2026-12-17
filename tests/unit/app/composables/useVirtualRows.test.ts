// @vitest-environment happy-dom

import { afterEach, describe, expect, it } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, watch } from 'vue';
import {
    createVirtualRowGeometry,
    resolveVirtualRowRevealScrollTop,
    resolveVirtualRowWindow,
    useVirtualRows,
} from '@app/composables/useVirtualRows';

const rowHeights = [36, 84, 36, 84] as const;

describe('virtual row geometry', () => {
    it('places uniform rows by arithmetic', () => {
        const geometry = createVirtualRowGeometry({ count: 50_000, rowHeight: 42 });
        expect(geometry.totalHeight).toBe(2_100_000);
        expect(geometry.offsetOf(49_999)).toBe(2_099_958);
        expect(geometry.offsetOf(50_000)).toBe(2_100_000);
        expect(geometry.indexAt(2_099_958)).toBe(49_999);
        expect(geometry.indexAt(2_099_957)).toBe(49_998);
        expect(geometry.indexAt(-10)).toBe(0);
        expect(geometry.indexAt(9_999_999)).toBe(49_999);
        expect(geometry.heightOf(50_000)).toBe(0);
    });

    it('places variable rows by their prefix sums', () => {
        const geometry = createVirtualRowGeometry({ rowHeights });
        expect(geometry.totalHeight).toBe(240);
        expect([0, 1, 2, 3, 4].map((index) => geometry.offsetOf(index))).toEqual([0, 36, 120, 156, 240]);
        expect([0, 35, 36, 119, 120, 155, 156, 239, 240].map((offset) => geometry.indexAt(offset))).toEqual([0, 0, 1, 1, 2, 2, 3, 3, 3]);
        expect(geometry.heightOf(1)).toBe(84);
    });

    it('agrees with a uniform geometry when every variable row has the same height', () => {
        const uniform = createVirtualRowGeometry({ count: 1_000, rowHeight: 17 });
        const variable = createVirtualRowGeometry({ rowHeights: Array.from({ length: 1_000 }, () => 17) });
        for (const offset of [0, 16, 17, 8_499, 8_500, 16_983, 16_999]) {
            expect(variable.indexAt(offset)).toBe(uniform.indexAt(offset));
        }
    });

    it('keeps zero-height rows addressable and an empty list empty', () => {
        const geometry = createVirtualRowGeometry({ rowHeights: [10, 0, 0, 10] });
        expect(geometry.indexAt(10)).toBe(3);
        expect(geometry.offsetOf(2)).toBe(10);
        expect(resolveVirtualRowWindow(createVirtualRowGeometry({ rowHeights: [] }), 0, 500, 5)).toEqual({ start: 0, end: 0 });
    });

    it('windows the rows a viewport shows plus the overscan on both sides', () => {
        const geometry = createVirtualRowGeometry({ count: 10_000, rowHeight: 42 });
        // Rows 100..114 intersect a 600 px viewport at 4,200 px.
        expect(resolveVirtualRowWindow(geometry, 4_200, 600, 12)).toEqual({ start: 88, end: 127 });
        expect(resolveVirtualRowWindow(geometry, 0, 600, 12)).toEqual({ start: 0, end: 27 });
        expect(resolveVirtualRowWindow(geometry, 420_000 - 600, 600, 12)).toEqual({ start: 9_973, end: 10_000 });
        // An unmeasured viewport still mounts its first row and the overscan.
        expect(resolveVirtualRowWindow(geometry, 0, 0, 6)).toEqual({ start: 0, end: 7 });
    });
});

describe('virtual row reveal', () => {
    const geometry = createVirtualRowGeometry({ rowHeights });

    it('moves only by the overflow when the requested span is below the viewport', () => {
        expect(resolveVirtualRowRevealScrollTop(geometry, 2, 3, 36, 120)).toBe(120);
    });

    it('aligns a span above the viewport to its top', () => {
        expect(resolveVirtualRowRevealScrollTop(geometry, 1, 1, 100, 120)).toBe(36);
    });

    it('pins the first row when the requested span is taller than the viewport', () => {
        expect(resolveVirtualRowRevealScrollTop(geometry, 1, 3, 0, 120)).toBe(36);
    });

    it('leaves a fully visible span in place', () => {
        expect(resolveVirtualRowRevealScrollTop(geometry, 1, 2, 20, 140)).toBeNull();
    });

    it('clamps indexes outside the list', () => {
        expect(resolveVirtualRowRevealScrollTop(geometry, 7, 9, 0, 100)).toBe(140);
        expect(resolveVirtualRowRevealScrollTop(createVirtualRowGeometry({ rowHeights: [] }), 0, 0, 0, 100)).toBeNull();
    });
});

describe('useVirtualRows', () => {
    const unmounts: Array<() => void> = [];
    afterEach(() => {
        for (const unmount of unmounts.splice(0)) {
            unmount();
        }
    });

    function mountRows(count: number, viewportPx: number) {
        const source = ref(Array.from({ length: count }, (_, index) => `row-${index}`));
        const rowHeight = ref(42);
        let api!: ReturnType<typeof useVirtualRows<string>>;
        let windowPublications = 0;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    api = useVirtualRows(source, { rowHeight }, 4);
                    watch(api.rows, () => {
                        windowPublications += 1;
                    });
                    return () =>
                        h('div', { ref: api.containerProps.ref, onScroll: api.containerProps.onScroll, class: 'list' }, [
                            h(
                                'div',
                                api.wrapperProps.value,
                                api.rows.value.map((row) => h('div', { key: row.index, 'data-row': row.data })),
                            ),
                        ]);
                },
            }),
        );
        app.mount(host);
        const container = host.querySelector<HTMLElement>('.list')!;
        Object.defineProperty(container, 'clientHeight', { configurable: true, value: viewportPx });
        unmounts.push(() => {
            app.unmount();
            host.remove();
        });
        return {
            api,
            container,
            host,
            rowHeight,
            source,
            publications: () => windowPublications,
            async scrollTo(top: number) {
                container.scrollTop = top;
                container.dispatchEvent(new Event('scroll'));
                await nextTick();
            },
            renderedRows: () => [...host.querySelectorAll<HTMLElement>('[data-row]')].map((row) => row.dataset.row),
        };
    }

    it('mounts the rows at a scrolled offset and sizes the spacer from the shared geometry', async () => {
        const list = mountRows(50_000, 420);
        await list.scrollTo(42 * 30_000);
        const rendered = list.renderedRows();
        expect(rendered[0]).toBe('row-29996');
        expect(rendered.at(-1)).toBe('row-30013');
        const wrapper = list.container.firstElementChild as HTMLElement;
        expect(wrapper.style.marginTop).toBe(`${42 * 29_996}px`);
        expect(wrapper.style.height).toBe(`${42 * (50_000 - 29_996)}px`);
    });

    it('publishes a new window only when a row crosses the viewport edge', async () => {
        // A 400 px viewport at 4,200 px shows rows 100..109; row 110 enters at 4,221 px.
        const list = mountRows(10_000, 400);
        await list.scrollTo(4_200);
        const before = list.publications();
        for (let offset = 4_201; offset <= 4_220; offset += 3) {
            await list.scrollTo(offset);
        }
        expect(list.publications()).toBe(before);
        await list.scrollTo(4_221);
        expect(list.publications()).toBe(before + 1);
    });

    it('reveals a far row with the least scroll and remounts around it', async () => {
        const list = mountRows(10_000, 420);
        await list.scrollTo(0);
        expect(list.api.revealRows(5_000)).toBe(true);
        await nextTick();
        // Below the viewport: its bottom edge meets the viewport's.
        expect(list.container.scrollTop).toBe(5_001 * 42 - 420);
        expect(list.renderedRows()).toContain('row-5000');
        expect(list.api.revealRows(4_995)).toBe(false);
    });

    it('follows a row-height change without a scroll event', async () => {
        const list = mountRows(1_000, 420);
        await list.scrollTo(4_200);
        list.rowHeight.value = 84;
        await nextTick();
        expect(list.renderedRows()[0]).toBe('row-46');
        expect((list.container.firstElementChild as HTMLElement).style.height).toBe(`${84 * (1_000 - 46)}px`);
    });
});
