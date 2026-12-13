// @vitest-environment happy-dom
import { createApp, h, nextTick, reactive, ref } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import { COMPACT_SHELL_MEDIA_QUERY, useCompactViewport } from '@app/composables/useCompactViewport';

const { useMediaQuery } = vi.hoisted(() => ({ useMediaQuery: vi.fn() }));
vi.mock('@vueuse/core', () => ({ useMediaQuery }));

it('uses compact geometry only for a mounted browser route with matching media', async () => {
    const route = reactive({ path: '/' });
    const matches = ref(true);
    useMediaQuery.mockReturnValue(matches);
    vi.stubGlobal('useRoute', () => route);
    const host = document.createElement('div');
    let duringSetup = true;
    const app = createApp({
        setup() {
            const { isCompactViewport } = useCompactViewport();
            duringSetup = isCompactViewport.value;
            return () => h('output', String(isCompactViewport.value));
        },
    });
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        vi.unstubAllGlobals();
    });
    expect(duringSetup).toBe(false);
    await nextTick();
    expect(useMediaQuery).toHaveBeenCalledWith(COMPACT_SHELL_MEDIA_QUERY);
    expect(host.textContent).toBe('true');
    route.path = '/electron';
    await nextTick();
    expect(host.textContent).toBe('false');
    route.path = '/';
    matches.value = false;
    await nextTick();
    expect(host.textContent).toBe('false');
});
