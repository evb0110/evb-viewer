import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, nextTick, ref } from 'vue';
import { useDocumentViewportLayoutLifecycle } from '@app/modules/document-viewer/lifecycle/useDocumentViewportLayoutLifecycle';

function createViewport(scrollTop: number) {
    return {
        clientHeight: 100,
        clientWidth: 100,
        scrollHeight: 2_000,
        scrollLeft: 0,
        scrollTop,
        scrollWidth: 100,
    } as HTMLElement;
}

describe('useDocumentViewportLayoutLifecycle', () => {
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('preserves one semantic page anchor across progressive geometry mutations', async () => {
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            callback(0);
            return 1;
        });
        const scope = effectScope();
        const viewport = createViewport(0);
        const viewerContainer = ref<HTMLElement | null>(viewport);
        const pageLayouts = ref([
            {
                top: 0,
                width: 100,
                height: 100,
            },
            {
                top: 0,
                width: 100,
                height: 100,
            },
            {
                top: 0,
                width: 100,
                height: 100,
            },
        ]);
        const writes: number[] = [];
        const lifecycle = scope.run(() =>
            useDocumentViewportLayoutLifecycle({
                viewerContainer,
                pageLayouts,
                capturePageIndex: () => 2,
                captureRestoreEpoch: () => 1,
                canRestore: (epoch) => epoch === 1,
                applyRestoredScroll: (restored, onApplied) => {
                    viewport.scrollLeft = restored.left;
                    viewport.scrollTop = restored.top;
                    writes.push(restored.top);
                    onApplied?.();
                    return true;
                },
            }),
        );
        if (!lifecycle) {
            throw new Error('Failed to create viewport layout lifecycle');
        }

        const transaction = {};
        lifecycle.beginLayoutTransaction(transaction);
        lifecycle.preserveLayoutMutation(() => {
            pageLayouts.value = [
                {
                    top: 0,
                    width: 100,
                    height: 100,
                },
                {
                    top: 120,
                    width: 100,
                    height: 100,
                },
                {
                    top: 240,
                    width: 100,
                    height: 100,
                },
            ];
        });
        expect(viewport.scrollTop).toBe(240);

        lifecycle.preserveLayoutMutation(() => {
            pageLayouts.value = [
                {
                    top: 0,
                    width: 100,
                    height: 100,
                },
                {
                    top: 120,
                    width: 100,
                    height: 100,
                },
                {
                    top: 240,
                    width: 100,
                    height: 100,
                },
            ];
        });
        await lifecycle.endLayoutTransaction(transaction);
        await nextTick();

        expect(viewport.scrollTop).toBe(240);
        expect(writes.at(-1)).toBe(240);
        scope.stop();
    });

    it('keeps the first mode-change anchor when metric publication coalesces before the restore frame', async () => {
        const frames: FrameRequestCallback[] = [];
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            frames.push(callback);
            return frames.length;
        });
        const scope = effectScope();
        const viewport = createViewport(216_250);
        Object.defineProperties(viewport, {
            clientHeight: { value: 550 },
            clientWidth: { value: 885 },
        });
        const mode = ref<'fit-width' | 'fit-height'>('fit-width');
        const metricRevision = ref(0);
        const pageLayouts = computed(() => {
            // Metric publication can invalidate the same geometry collection
            // while the fit-mode restore is waiting for its frame.
            void metricRevision.value;
            const pageHeight = mode.value === 'fit-width' ? 845 : 510;
            const pageWidth = pageHeight;
            return Array.from({ length: 501 }, (_, index) => ({
                top: 20 + index * (pageHeight + 20),
                width: pageWidth,
                height: pageHeight,
            }));
        });
        const lifecycle = scope.run(() =>
            useDocumentViewportLayoutLifecycle({
                viewerContainer: ref<HTMLElement | null>(viewport),
                pageLayouts,
                captureRestoreEpoch: () => 1,
                canRestore: () => true,
                applyRestoredScroll: (restored, onApplied) => {
                    viewport.scrollLeft = restored.left;
                    viewport.scrollTop = restored.top;
                    onApplied?.();
                    return true;
                },
            }),
        );
        if (!lifecycle) {
            throw new Error('Failed to create viewport layout lifecycle');
        }

        // The mode watcher captures page 251 from the previous fit-width
        // geometry and projects it before the DOM adopts the new layout.
        // Page 251 filled the viewport, so Fit Height shows all of it at the
        // top: 20 + 250 * 530 - 20.
        void pageLayouts.value;
        mode.value = 'fit-height';
        await nextTick();
        await nextTick();

        // Metric publication must preserve that semantic position while the
        // queued post-patch restore remains pending.
        lifecycle.preserveLayoutMutation(() => {
            metricRevision.value += 1;
        });
        expect(viewport.scrollTop).toBeCloseTo(132_500, 1);
        frames.splice(0).forEach((callback) => callback(0));

        expect(viewport.scrollTop).toBeCloseTo(132_500, 1);
        scope.stop();
    });

    it('retargets an active geometry transaction after viewport navigation', async () => {
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            callback(0);
            return 1;
        });
        const scope = effectScope();
        const viewport = createViewport(0);
        const viewerContainer = ref<HTMLElement | null>(viewport);
        const pageLayouts = ref([
            {
                top: 0,
                width: 100,
                height: 100,
            },
            {
                top: 120,
                width: 100,
                height: 100,
            },
            {
                top: 240,
                width: 100,
                height: 100,
            },
        ]);
        const lifecycle = scope.run(() =>
            useDocumentViewportLayoutLifecycle({
                viewerContainer,
                pageLayouts,
                captureRestoreEpoch: () => 1,
                canRestore: () => true,
                applyRestoredScroll: (restored, onApplied) => {
                    viewport.scrollLeft = restored.left;
                    viewport.scrollTop = restored.top;
                    onApplied?.();
                    return true;
                },
            }),
        );
        if (!lifecycle) {
            throw new Error('Failed to create viewport layout lifecycle');
        }

        const transaction = {};
        lifecycle.beginLayoutTransaction(transaction);
        viewport.scrollTop = 240;
        lifecycle.commitReadingPoint();
        lifecycle.preserveLayoutMutation(() => {
            pageLayouts.value = [
                {
                    top: 0,
                    width: 100,
                    height: 500,
                },
                {
                    top: 520,
                    width: 100,
                    height: 100,
                },
                {
                    top: 640,
                    width: 100,
                    height: 100,
                },
            ];
        });
        await lifecycle.endLayoutTransaction(transaction);

        expect(viewport.scrollTop).toBe(640);
        scope.stop();
    });

    it('cancels a pointer-authored transaction before a scrollbar drag emits scroll', async () => {
        const frames: FrameRequestCallback[] = [];
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            frames.push(callback);
            return frames.length;
        });
        const scope = effectScope();
        const viewport = createViewport(600);
        viewport.getBoundingClientRect = () => ({
            bottom: 100,
            height: 100,
            left: 0,
            right: 100,
            top: 0,
            width: 100,
            x: 0,
            y: 0,
            toJSON: () => ({}),
        });
        const pageLayouts = ref([
            {
                top: 16,
                width: 400,
                height: 1_000,
            },
        ]);
        const appliedScrolls: number[] = [];
        const lifecycle = scope.run(() =>
            useDocumentViewportLayoutLifecycle({
                viewerContainer: ref<HTMLElement | null>(viewport),
                pageLayouts,
                captureRestoreEpoch: () => 1,
                canRestore: () => true,
                applyRestoredScroll: (restored, onApplied) => {
                    appliedScrolls.push(restored.top);
                    viewport.scrollTop = restored.top;
                    onApplied?.();
                    return true;
                },
            }),
        );
        if (!lifecycle) {
            throw new Error('Failed to create viewport layout lifecycle');
        }

        const transaction = {};
        lifecycle.beginLayoutTransaction(transaction);
        lifecycle.capturePointerAnchor(
            {
                clientX: 50,
                clientY: 50,
            },
            100,
        );
        pageLayouts.value = [
            {
                top: 16,
                width: 800,
                height: 2_000,
            },
        ];
        await nextTick();
        lifecycle.cancelPendingRestore();
        await lifecycle.endLayoutTransaction(transaction);
        frames.splice(0).forEach((callback) => callback(0));
        viewport.scrollTop = 900;
        await nextTick();

        expect(appliedScrolls).toEqual([]);
        expect(viewport.scrollTop).toBe(900);
        scope.stop();
    });

    it('keeps a pointer restore authoritative over an intervening layout-clamp scroll', async () => {
        const frames: FrameRequestCallback[] = [];
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            frames.push(callback);
            return frames.length;
        });
        const scope = effectScope();
        const viewport = createViewport(600);
        viewport.scrollLeft = 500;
        viewport.getBoundingClientRect = () => ({
            bottom: 500,
            height: 400,
            left: 50,
            right: 550,
            top: 100,
            width: 500,
            x: 50,
            y: 100,
            toJSON: () => ({}),
        });
        Object.defineProperties(viewport, {
            clientHeight: { value: 400 },
            clientWidth: { value: 500 },
        });
        const pageLayouts = ref([
            {
                left: 300,
                top: 16,
                width: 400,
                height: 1_000,
            },
        ]);
        const lifecycle = scope.run(() =>
            useDocumentViewportLayoutLifecycle({
                viewerContainer: ref<HTMLElement | null>(viewport),
                pageLayouts,
                captureRestoreEpoch: () => 1,
                canRestore: () => true,
                applyRestoredScroll: (restored, onApplied) => {
                    viewport.scrollLeft = restored.left;
                    viewport.scrollTop = restored.top;
                    onApplied?.();
                    return true;
                },
            }),
        );
        if (!lifecycle) {
            throw new Error('Failed to create viewport layout lifecycle');
        }

        lifecycle.capturePointerAnchor({
            clientX: 150,
            clientY: 200,
        });
        pageLayouts.value = [
            {
                left: 600,
                top: 16,
                width: 800,
                height: 2_000,
            },
        ];
        await nextTick();
        await nextTick();
        expect(frames).toHaveLength(1);

        viewport.scrollLeft = 0;
        viewport.scrollTop = 0;
        expect(lifecycle.hasPendingPointerRestore()).toBe(true);
        frames.splice(0).forEach((callback) => callback(0));

        expect(viewport.scrollLeft).toBe(1_100);
        expect(viewport.scrollTop).toBe(1_284);
        scope.stop();
    });

    it('keeps the resize anchor when a pane deactivation cancels restores during a split', async () => {
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            callback(0);
            return 1;
        });
        const scope = effectScope();
        const viewport = createViewport(240);
        const isResizing = ref(false);
        const pageLayouts = ref(
            [0, 120, 240].map((top) => ({
                top,
                width: 100,
                height: 100,
            })),
        );
        const lifecycle = scope.run(() =>
            useDocumentViewportLayoutLifecycle({
                viewerContainer: ref<HTMLElement | null>(viewport),
                pageLayouts,
                isResizing,
                captureRestoreEpoch: () => 1,
                canRestore: () => true,
                applyRestoredScroll: (restored, onApplied) => {
                    viewport.scrollTop = restored.top;
                    onApplied?.();
                    return true;
                },
            }),
        );
        if (!lifecycle) {
            throw new Error('Failed to create viewport layout lifecycle');
        }

        isResizing.value = true;
        lifecycle.cancelPendingRestore();
        // Moving the pane into its split slot resets the DOM scroll offset.
        viewport.scrollTop = 0;
        pageLayouts.value = [0, 60, 120].map((top) => ({
            top,
            width: 50,
            height: 50,
        }));
        await nextTick();
        await nextTick();

        expect(viewport.scrollTop).toBe(95);
        scope.stop();
    });
});

describe('useDocumentViewportLayoutLifecycle reading point', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    const pageLayoutsAt = (scale: number) =>
        Array.from({ length: 6 }, (_, index) => ({
            left: 0,
            top: index * (100 * scale + 20),
            width: 100 * scale,
            height: 100 * scale,
        }));

    /**
     * A page-source view as its runtime drives the lifecycle: writes land and
     * then run their `onApplied`, a navigation and a user scroll commit the
     * point, echoes and residue commit nothing, and hiding zeroes the box.
     */
    function createReader() {
        const frames: FrameRequestCallback[] = [];
        vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
            frames.push(callback);
            return frames.length;
        });
        const scope = effectScope();
        const viewport = createViewport(0);
        const setClientHeight = (value: number) =>
            Object.defineProperty(viewport, 'clientHeight', {
                configurable: true,
                value,
            });
        setClientHeight(100);
        viewport.getBoundingClientRect = () =>
            ({
                left: 0,
                top: 0,
            }) as DOMRect;
        const pageLayouts = ref(pageLayoutsAt(1));
        const state = {
            // The physical segment's origin: logical offset = origin + scrollTop.
            origin: 0,
            // The scroll range the DOM allows before Vue patches the new height.
            maxScrollTop: Number.POSITIVE_INFINITY,
        };
        const writes: number[] = [];
        const readLogicalTop = () => state.origin + viewport.scrollTop;
        const lifecycle = scope.run(() =>
            useDocumentViewportLayoutLifecycle({
                viewerContainer: ref<HTMLElement | null>(viewport),
                pageLayouts,
                readViewport: (container) => ({
                    clientHeight: container.clientHeight,
                    clientWidth: container.clientWidth,
                    scrollHeight: container.scrollHeight,
                    scrollLeft: container.scrollLeft,
                    scrollTop: state.origin + container.scrollTop,
                    scrollWidth: container.scrollWidth,
                }),
                captureRestoreEpoch: () => 1,
                canRestore: () => viewport.clientHeight > 0,
                applyRestoredScroll: (restored, onApplied) => {
                    viewport.scrollLeft = restored.left;
                    viewport.scrollTop = Math.min(restored.top, state.maxScrollTop) - state.origin;
                    writes.push(readLogicalTop());
                    onApplied?.();
                    return true;
                },
            }),
        );
        if (!lifecycle) {
            throw new Error('Failed to create viewport layout lifecycle');
        }
        return {
            lifecycle,
            pageLayouts,
            setClientHeight,
            state,
            viewport,
            writes,
            readLogicalTop,
            async flush() {
                await nextTick();
                await nextTick();
                while (frames.length > 0) {
                    frames.splice(0).forEach((callback) => callback(0));
                    await nextTick();
                }
            },
            navigate(top: number) {
                viewport.scrollTop = top - state.origin;
                lifecycle.commitReadingPoint();
            },
            userScroll(top: number) {
                lifecycle.cancelPendingRestore();
                viewport.scrollTop = top - state.origin;
                lifecycle.commitReadingPoint();
            },
            /** A tab switch resets the wheel session first; a tab move does not. */
            hide({ tabSwitch = true } = {}) {
                if (tabSwitch) {
                    lifecycle.cancelPendingRestore();
                }
                lifecycle.suspend();
                setClientHeight(0);
                viewport.scrollTop = 0;
            },
            /** Showing lays the box out a flush before the restore places the point. */
            reveal() {
                setClientHeight(100);
            },
            show() {
                setClientHeight(100);
                lifecycle.resume();
            },
            stop: () => scope.stop(),
        };
    }

    it('places a navigation that lands before a queued restore frame', async () => {
        const reader = createReader();
        reader.navigate(0);
        // Metric publication queues a restore of page one's point.
        reader.lifecycle.preserveLayoutMutation(() => {
            reader.pageLayouts.value = pageLayoutsAt(2);
        });
        await nextTick();
        // Page one's point, before paint: the mutation and the watcher project it.
        expect(new Set(reader.writes)).toEqual(new Set([50]));
        // scrollToPage(2) lands before the restore's frame.
        reader.navigate(220);
        await reader.flush();

        expect(reader.readLogicalTop()).toBe(220);
        expect(reader.writes.at(-1)).toBe(220);
        expect(reader.lifecycle.readReadingPoint()?.pageIndex).toBe(1);
        reader.stop();
    });

    it('keeps the point when the restore write before paint is clamped', async () => {
        const reader = createReader();
        reader.navigate(240);
        const point = reader.lifecycle.readReadingPoint();
        reader.state.maxScrollTop = 300;
        reader.lifecycle.preserveLayoutMutation(() => {
            reader.pageLayouts.value = pageLayoutsAt(3);
        });
        // The DOM still has the old height: the write and its echo read 300.
        expect(reader.writes).toEqual([300]);
        expect(reader.lifecycle.readReadingPoint()).toEqual(point);
        reader.state.maxScrollTop = Number.POSITIVE_INFINITY;
        await reader.flush();

        expect(reader.readLogicalTop()).toBe(740);
        expect(reader.lifecycle.readReadingPoint()?.pageIndex).toBe(2);
        expect(reader.lifecycle.readReadingPoint()?.yRatio).toBeCloseTo(0.5, 5);
        reader.stop();
    });

    it('keeps the point through command residue the write port repairs', async () => {
        const reader = createReader();
        reader.navigate(240);
        const point = reader.lifecycle.readReadingPoint();
        // A superseded gesture's last inertial delta: the runtime commits nothing.
        reader.viewport.scrollTop = 263;
        expect(reader.lifecycle.readReadingPoint()).toEqual(point);
        reader.hide();
        reader.show();
        await reader.flush();

        expect(reader.readLogicalTop()).toBe(240);
        reader.stop();
    });

    it('keeps the document offset across a segment rebase after a user scroll', async () => {
        const reader = createReader();
        reader.userScroll(360);
        const point = reader.lifecycle.readReadingPoint();
        // The rebase keeps the logical offset in a new physical segment.
        reader.state.origin = 300;
        reader.viewport.scrollTop = 60;
        reader.lifecycle.commitReadingPoint();
        expect(reader.lifecycle.readReadingPoint()).toEqual(point);
        reader.hide();
        reader.show();
        await reader.flush();

        expect(reader.readLogicalTop()).toBe(360);
        expect(reader.viewport.scrollTop).toBe(60);
        reader.stop();
    });

    it('does not take the reset offset of a shown view before its point is placed', async () => {
        const reader = createReader();
        reader.navigate(360);
        const point = reader.lifecycle.readReadingPoint();
        reader.hide();
        reader.reveal();
        // Metric hydration and publication run in the flush before the restore.
        const transition = {};
        reader.lifecycle.beginLayoutTransaction(transition);
        reader.lifecycle.endLayoutTransaction(transition, false);
        reader.lifecycle.preserveLayoutMutation(() => {
            reader.pageLayouts.value = pageLayoutsAt(1);
        });
        await nextTick();
        expect(reader.lifecycle.readReadingPoint()).toEqual(point);
        reader.lifecycle.resume();
        await reader.flush();

        expect(reader.readLogicalTop()).toBe(360);
        reader.stop();
    });

    it('lets a navigation that lands while a view is being shown win over its restore', async () => {
        const reader = createReader();
        reader.navigate(360);
        reader.hide();
        reader.reveal();
        reader.navigate(120);
        reader.lifecycle.resume();
        await reader.flush();

        expect(reader.readLogicalTop()).toBe(120);
        expect(reader.lifecycle.readReadingPoint()?.pageIndex).toBe(1);
        reader.stop();
    });

    it('returns to the zoomed point on every tab return and forgets it for another document', async () => {
        const reader = createReader();
        reader.navigate(240);
        reader.userScroll(275);
        for (const scale of [1.5, 2.25]) {
            reader.pageLayouts.value = pageLayoutsAt(scale);
            await reader.flush();
            const zoomed = {
                left: reader.viewport.scrollLeft,
                top: reader.readLogicalTop(),
            };
            reader.hide();
            reader.show();
            await reader.flush();
            expect(reader.viewport.scrollLeft).toBeCloseTo(zoomed.left, 5);
            expect(reader.readLogicalTop()).toBeCloseTo(zoomed.top, 5);
        }
        // A pointer zoom commits the centre its restore placed.
        reader.lifecycle.capturePointerAnchor({
            clientX: 20,
            clientY: 80,
        });
        reader.pageLayouts.value = pageLayoutsAt(3);
        await reader.flush();
        const pointerZoomed = reader.readLogicalTop();
        reader.hide();
        reader.show();
        await reader.flush();
        expect(reader.readLogicalTop()).toBeCloseTo(pointerZoomed, 5);

        reader.lifecycle.resetReadingPoint();
        const writes = reader.writes.length;
        reader.hide();
        reader.show();
        await reader.flush();
        expect(reader.writes).toHaveLength(writes);
        reader.stop();
    });
});
