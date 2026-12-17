import { useResizeObserver } from '@vueuse/core';
import type { MaybeRefOrGetter } from 'vue';

/**
 * Row geometry of a vertically virtualized list: the one owner of row offsets
 * that scrolling, reveal and keyboard navigation all read. Uniform rows are
 * plain arithmetic; variable rows keep prefix sums built once per height
 * change, so a scroll costs a binary search instead of a walk from row 0.
 */
export interface IVirtualRowGeometry {
    readonly count: number;
    readonly totalHeight: number;
    /** Top edge of `index`; `offsetOf(count)` is the total height. */
    offsetOf(index: number): number;
    heightOf(index: number): number;
    /** The row whose box contains `offset`, clamped to the list. */
    indexAt(offset: number): number;
}

export interface IVirtualRowWindow {
    readonly start: number;
    readonly end: number;
}

export interface IVirtualRow<T> {
    readonly data: T;
    readonly index: number;
}

function clampIndex(index: number, count: number) {
    return Math.min(Math.max(0, Math.trunc(index)), count);
}

export function createVirtualRowGeometry(
    rows: { count: number; rowHeight: number } | { rowHeights: readonly number[] },
): IVirtualRowGeometry {
    if ('rowHeight' in rows) {
        const count = Math.max(0, Math.trunc(rows.count));
        const rowHeight = Math.max(0, rows.rowHeight);
        return {
            count,
            totalHeight: count * rowHeight,
            offsetOf: (index) => clampIndex(index, count) * rowHeight,
            heightOf: (index) => (index >= 0 && index < count ? rowHeight : 0),
            indexAt: (offset) => (count === 0 || rowHeight === 0 ? 0 : Math.min(count - 1, Math.max(0, Math.floor(offset / rowHeight)))),
        };
    }
    const count = rows.rowHeights.length;
    const tops = new Float64Array(count + 1);
    for (let index = 0; index < count; index += 1) {
        tops[index + 1] = tops[index]! + Math.max(0, rows.rowHeights[index] ?? 0);
    }
    return {
        count,
        totalHeight: tops[count]!,
        offsetOf: (index) => tops[clampIndex(index, count)]!,
        heightOf: (index) => (index >= 0 && index < count ? tops[index + 1]! - tops[index]! : 0),
        indexAt(offset) {
            if (count === 0) {
                return 0;
            }
            // The last row whose top is at or above the offset.
            let low = 0;
            let high = count - 1;
            while (low < high) {
                const middle = (low + high + 1) >>> 1;
                if (tops[middle]! <= offset) {
                    low = middle;
                } else {
                    high = middle - 1;
                }
            }
            return low;
        },
    };
}

/** The rows a viewport shows, widened by `overscan` rows on each side. */
export function resolveVirtualRowWindow(
    geometry: IVirtualRowGeometry,
    scrollTop: number,
    viewportHeight: number,
    overscan: number,
): IVirtualRowWindow {
    if (geometry.count === 0) {
        return { start: 0, end: 0 };
    }
    const top = Math.max(0, scrollTop);
    const first = geometry.indexAt(top);
    const last = geometry.indexAt(Math.max(top, top + viewportHeight - 1));
    return {
        start: Math.max(0, first - overscan),
        end: Math.min(geometry.count, last + 1 + overscan),
    };
}

/**
 * The nearest scroll offset that fully exposes rows `startIndex`..`endIndex`,
 * or `null` when they are already in view. A span taller than the viewport
 * shows its first row.
 */
export function resolveVirtualRowRevealScrollTop(
    geometry: IVirtualRowGeometry,
    startIndex: number,
    endIndex: number,
    scrollTop: number,
    clientHeight: number,
): number | null {
    if (geometry.count === 0) {
        return null;
    }
    const lastIndex = geometry.count - 1;
    const first = Math.max(0, Math.min(startIndex, endIndex, lastIndex));
    const last = Math.max(first, Math.min(Math.max(startIndex, endIndex), lastIndex));
    const spanTop = geometry.offsetOf(first);
    const spanBottom = geometry.offsetOf(last + 1);
    const viewportTop = Math.max(0, scrollTop);
    const viewportHeight = Math.max(0, clientHeight);
    if (spanTop >= viewportTop && spanBottom <= viewportTop + viewportHeight) {
        return null;
    }
    if (spanBottom - spanTop > viewportHeight || spanTop < viewportTop) {
        return spanTop;
    }
    return Math.max(0, spanBottom - viewportHeight);
}

type TVirtualRowHeights = { rowHeight: MaybeRefOrGetter<number> } | { rowHeights: MaybeRefOrGetter<readonly number[]> };

/**
 * Binds a row geometry to a scroll container. The mounted window and its
 * spacer change only when the first or last mounted row changes, so scrolling
 * within a row publishes nothing.
 */
export function useVirtualRows<T>(source: MaybeRefOrGetter<readonly T[]>, heights: TVirtualRowHeights, overscan = 5) {
    const containerRef = shallowRef<HTMLElement | null>(null);
    const scrollTop = shallowRef(0);
    const viewportHeight = shallowRef(0);
    const geometry = computed(() =>
        'rowHeight' in heights
            ? createVirtualRowGeometry({ count: toValue(source).length, rowHeight: toValue(heights.rowHeight) })
            : createVirtualRowGeometry({ rowHeights: toValue(heights.rowHeights) }),
    );
    const mountedWindow = computed<IVirtualRowWindow>((previous) => {
        const next = resolveVirtualRowWindow(geometry.value, scrollTop.value, viewportHeight.value, overscan);
        return previous && previous.start === next.start && previous.end === next.end ? previous : next;
    });
    const rows = computed<readonly IVirtualRow<T>[]>(() => {
        const { start, end } = mountedWindow.value;
        return toValue(source)
            .slice(start, end)
            .map((data, offset) => ({ data, index: start + offset }));
    });
    const wrapperProps = computed(() => {
        const offsetTop = geometry.value.offsetOf(mountedWindow.value.start);
        return {
            style: {
                width: '100%',
                height: `${geometry.value.totalHeight - offsetTop}px`,
                marginTop: `${offsetTop}px`,
            },
        };
    });

    /** Reads the container's scroll offset and height; programmatic scrolls call it too. */
    function refresh() {
        const container = containerRef.value;
        if (container) {
            scrollTop.value = container.scrollTop;
            viewportHeight.value = container.clientHeight;
        }
    }

    /** Scrolls the least distance that shows the rows; returns whether it scrolled. */
    function revealRows(startIndex: number, endIndex = startIndex) {
        const container = containerRef.value;
        if (!container?.isConnected) {
            return false;
        }
        const next = resolveVirtualRowRevealScrollTop(geometry.value, startIndex, endIndex, container.scrollTop, container.clientHeight);
        if (next === null) {
            return false;
        }
        container.scrollTop = next;
        refresh();
        return true;
    }

    watch(containerRef, refresh);
    useResizeObserver(containerRef, refresh);

    return {
        rows,
        geometry,
        containerProps: {
            ref: containerRef,
            onScroll: refresh,
            style: { overflowY: 'auto' } as const,
        },
        wrapperProps,
        revealRows,
    };
}
