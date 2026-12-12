import type { IpcRenderer } from 'electron';
import { describe, expect, it, vi } from 'vitest';
import { DJVU_PLATFORM_FEATURE } from '@contracts/djvuPlatformFeature';
import { createPlatformFeaturePreloadClient } from '@electron/preload/ipcClient';

type TEventHandler = (event: unknown, payload: unknown) => void;
type TTestIpcRenderer = Pick<IpcRenderer, 'invoke' | 'on' | 'postMessage' | 'removeListener' | 'send'>;

function createIpcRendererHarness() {
    const listeners = new Map<string, TEventHandler>();
    const invoke = vi.fn(async (_channel: string, ..._args: unknown[]) => undefined);
    const on = vi.fn();
    const removeListener = vi.fn();
    const ipcRenderer: TTestIpcRenderer = {
        invoke,
        postMessage: vi.fn(),
        on,
        removeListener,
        send: vi.fn(),
    };
    on.mockImplementation((channel: string, handler: TEventHandler) => {
        listeners.set(channel, handler);
        return ipcRenderer;
    });
    removeListener.mockImplementation((channel: string, handler: TEventHandler) => {
        if (listeners.get(channel) === handler) {
            listeners.delete(channel);
        }
        return ipcRenderer;
    });
    return {
        ipcRenderer,
        invoke,
        listeners,
    };
}

describe('preload global event fan-out', () => {
    it('retries a failed DjVu subscription for a later consumer', async () => {
        const { ipcRenderer, invoke } = createIpcRendererHarness();
        invoke.mockRejectedValueOnce(new Error('lazy feature is reloading'));
        const client = createPlatformFeaturePreloadClient(ipcRenderer, DJVU_PLATFORM_FEATURE);

        client.onProgress(vi.fn());
        await new Promise<void>((resolve) => setImmediate(resolve));
        client.onProgress(vi.fn());
        await new Promise<void>((resolve) => setImmediate(resolve));

        expect(invoke).toHaveBeenCalledTimes(2);
        expect(invoke).toHaveBeenNthCalledWith(1, DJVU_PLATFORM_FEATURE.invokeChannels.subscribeProgress);
        expect(invoke).toHaveBeenNthCalledWith(2, DJVU_PLATFORM_FEATURE.invokeChannels.subscribeProgress);
    });
});
