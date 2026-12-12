// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, nextTick, type Ref } from 'vue';
import { useWorkspaceHostTeleportAvailability } from '@app/modules/workspace-shell/composables/useWorkspaceHostTeleportAvailability';

const TOOLBAR_HOST_ID = 'workspace-toolbar-teleport-host';
const STATUS_HOST_ID = 'workspace-status-teleport-host';

function mountAvailability() {
    let result!: {
        canTeleportToolbar: Ref<boolean>;
        canTeleportStatus: Ref<boolean>;
    };
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup() {
                result = useWorkspaceHostTeleportAvailability({
                    toolbarHostId: TOOLBAR_HOST_ID,
                    statusHostId: STATUS_HOST_ID,
                });
                return () => null;
            },
        }),
    );
    app.mount(host);
    return {
        ...result,
        unmount() {
            app.unmount();
            host.remove();
        },
    };
}

function appendTeleportHost(id: string) {
    const el = document.createElement('div');
    el.id = id;
    document.body.append(el);
    return el;
}

describe('useWorkspaceHostTeleportAvailability', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = '';
    });

    afterEach(() => {
        document.body.innerHTML = '';
        vi.useRealTimers();
    });

    it('discovers hosts mounted before nextTick completes', async () => {
        const mounted = mountAvailability();
        expect(mounted.canTeleportToolbar.value).toBe(false);
        expect(mounted.canTeleportStatus.value).toBe(false);

        appendTeleportHost(TOOLBAR_HOST_ID);
        appendTeleportHost(STATUS_HOST_ID);
        await nextTick();

        expect(mounted.canTeleportToolbar.value).toBe(true);
        expect(mounted.canTeleportStatus.value).toBe(true);

        mounted.unmount();
    });
});
