// @vitest-environment happy-dom
import { createApp, h, nextTick, reactive } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import { applyDocumentCompactLayout, COMPACT_SHELL_MEDIA_QUERY, useCompactViewport } from '@app/composables/useCompactViewport';

function createFakeMediaQueryList(initialMatches: boolean) {
    let matches = initialMatches;
    const listeners = new Set<(event: MediaQueryListEvent) => void>();
    const mediaQueryList = {
        get matches() {
            return matches;
        },
        media: COMPACT_SHELL_MEDIA_QUERY,
        addEventListener: vi.fn((_type: string, listener: (event: MediaQueryListEvent) => void) => {
            listeners.add(listener);
        }),
        removeEventListener: vi.fn((_type: string, listener: (event: MediaQueryListEvent) => void) => {
            listeners.delete(listener);
        }),
        setMatches(next: boolean) {
            matches = next;
            for (const listener of listeners) {
                listener({ matches: next, media: COMPACT_SHELL_MEDIA_QUERY } as MediaQueryListEvent);
            }
        },
        listenerCount() {
            return listeners.size;
        },
    };
    return mediaQueryList;
}

it('shares one matchMedia listener across callers, evaluates before first paint, and syncs data-shell-layout', async () => {
    const route = reactive({ path: '/' });
    const fakeMedia = createFakeMediaQueryList(true);
    const matchMediaSpy = vi.fn(() => fakeMedia);
    vi.stubGlobal('matchMedia', matchMediaSpy);
    vi.stubGlobal('useRoute', () => route);

    const host = document.createElement('div');
    let duringSetup = false;
    const app = createApp({
        setup() {
            const first = useCompactViewport();
            const second = useCompactViewport();
            duringSetup = first.isCompactViewport.value && second.isCompactViewport.value;
            return () => h('output', `${first.isCompactViewport.value}:${second.isCompactViewport.value}`);
        },
    });
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        applyDocumentCompactLayout(false);
        vi.unstubAllGlobals();
    });

    expect(duringSetup).toBe(true);
    expect(matchMediaSpy).toHaveBeenCalledTimes(1);
    expect(matchMediaSpy).toHaveBeenCalledWith(COMPACT_SHELL_MEDIA_QUERY);
    expect(fakeMedia.listenerCount()).toBe(1);
    expect(host.textContent).toBe('true:true');

    applyDocumentCompactLayout(true);
    expect(document.documentElement.getAttribute('data-shell-layout')).toBe('compact');

    route.path = '/electron';
    await nextTick();
    expect(host.textContent).toBe('false:false');

    route.path = '/';
    fakeMedia.setMatches(false);
    await nextTick();
    expect(host.textContent).toBe('false:false');

    applyDocumentCompactLayout(false);
    expect(document.documentElement.hasAttribute('data-shell-layout')).toBe(false);

    app.unmount();
    expect(fakeMedia.listenerCount()).toBe(0);
});
