import { afterEach, describe, expect, it, vi } from 'vitest';
import { effectScope } from 'vue';
import { useWindowDevicePixelRatio } from '@app/composables/useWindowDevicePixelRatio';

class FakeMediaQueryList extends EventTarget {
    listenerCount = 0;
    public readonly media: string;

    constructor(media: string) {
        super();
        this.media = media;
    }

    override addEventListener(
        type: string,
        listener: EventListenerOrEventListenerObject | null,
        options?: boolean | AddEventListenerOptions,
    ) {
        if (type === 'change') {
            this.listenerCount += 1;
        }
        super.addEventListener(type, listener, options);
    }

    override removeEventListener(
        type: string,
        listener: EventListenerOrEventListenerObject | null,
        options?: boolean | EventListenerOptions,
    ) {
        if (type === 'change') {
            this.listenerCount -= 1;
        }
        super.removeEventListener(type, listener, options);
    }
}

class FakeWindow extends EventTarget {
    devicePixelRatio: number;
    resizeListenerCount = 0;
    readonly mediaQueries: FakeMediaQueryList[] = [];
    matchMedia?: (query: string) => MediaQueryList;

    constructor(initialDpr: number, withMatchMedia = true) {
        super();
        this.devicePixelRatio = initialDpr;
        if (withMatchMedia) {
            this.matchMedia = (query: string) => {
                const list = new FakeMediaQueryList(query);
                this.mediaQueries.push(list);
                return list as unknown as MediaQueryList;
            };
        }
    }

    override addEventListener(
        type: string,
        listener: EventListenerOrEventListenerObject | null,
        options?: boolean | AddEventListenerOptions,
    ) {
        if (type === 'resize') {
            this.resizeListenerCount += 1;
        }
        super.addEventListener(type, listener, options);
    }

    override removeEventListener(
        type: string,
        listener: EventListenerOrEventListenerObject | null,
        options?: boolean | EventListenerOptions,
    ) {
        if (type === 'resize') {
            this.resizeListenerCount -= 1;
        }
        super.removeEventListener(type, listener, options);
    }
}

describe('useWindowDevicePixelRatio', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('normalizes zero, NaN, and missing window to 1', () => {
        vi.stubGlobal('window', undefined);
        const ssrScope = effectScope();
        const ssrRatio = ssrScope.run(() => useWindowDevicePixelRatio());
        expect(ssrRatio?.value).toBe(1);
        ssrScope.stop();

        for (const rawDpr of [0, Number.NaN]) {
            const fakeWindow = new FakeWindow(rawDpr);
            vi.stubGlobal('window', fakeWindow);
            const scope = effectScope();
            const ratio = scope.run(() => useWindowDevicePixelRatio());
            expect(ratio?.value).toBe(1);
            expect(fakeWindow.mediaQueries[0]?.media).toBe('(resolution: 1dppx)');
            scope.stop();
        }
    });
    it('updates DPR on resize-only changes with and without matchMedia', () => {
        const fakeWindowWithMatchMedia = new FakeWindow(1, true);
        vi.stubGlobal('window', fakeWindowWithMatchMedia);
        const scopeWithMatchMedia = effectScope();
        const ratioWithMatchMedia = scopeWithMatchMedia.run(() => useWindowDevicePixelRatio())!;

        fakeWindowWithMatchMedia.devicePixelRatio = 2;
        fakeWindowWithMatchMedia.dispatchEvent(new Event('resize'));
        expect(ratioWithMatchMedia.value).toBe(2);
        expect(fakeWindowWithMatchMedia.mediaQueries[0]?.listenerCount).toBe(0);
        expect(fakeWindowWithMatchMedia.mediaQueries[1]?.media).toBe('(resolution: 2dppx)');
        expect(fakeWindowWithMatchMedia.mediaQueries[1]?.listenerCount).toBe(1);
        scopeWithMatchMedia.stop();
        expect(fakeWindowWithMatchMedia.mediaQueries[1]?.listenerCount).toBe(0);
        expect(fakeWindowWithMatchMedia.resizeListenerCount).toBe(0);

        const fakeWindowWithoutMatchMedia = new FakeWindow(1, false);
        vi.stubGlobal('window', fakeWindowWithoutMatchMedia);
        const scopeWithoutMatchMedia = effectScope();
        const ratioWithoutMatchMedia = scopeWithoutMatchMedia.run(() => useWindowDevicePixelRatio())!;

        fakeWindowWithoutMatchMedia.devicePixelRatio = 2.5;
        fakeWindowWithoutMatchMedia.dispatchEvent(new Event('resize'));
        expect(ratioWithoutMatchMedia.value).toBe(2.5);

        // Normalizes zero back to 1 on subsequent resize
        fakeWindowWithoutMatchMedia.devicePixelRatio = 0;
        fakeWindowWithoutMatchMedia.dispatchEvent(new Event('resize'));
        expect(ratioWithoutMatchMedia.value).toBe(1);

        scopeWithoutMatchMedia.stop();
        expect(fakeWindowWithoutMatchMedia.resizeListenerCount).toBe(0);
    });
});
