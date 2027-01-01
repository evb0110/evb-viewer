import { EventEmitter } from 'node:events';
import { afterEach, describe, expect, it } from 'vitest';
import { attachAndroidWebViewPage, waitForMountedShellPage } from '../../integration/android/shellSmoke.mjs';

interface IFakePage {
    id: string;
    isClosed: () => boolean;
    context: () => IFakeContext;
    waitForSelector: (selector: string, options: { timeout: number }) => Promise<void>;
    close: () => void;
}

interface IFakeContext {
    pages: () => IFakePage[];
    waitForEvent: (event: string, options: { timeout: number }) => Promise<IFakePage>;
    addPage: (page: IFakePage) => void;
    dispose: () => void;
}

const activeContexts: IFakeContext[] = [];

afterEach(() => {
    for (const context of activeContexts.splice(0)) {
        context.dispose();
    }
});

function createFakeContext(): IFakeContext {
    const emitter = new EventEmitter();
    const list: IFakePage[] = [];
    const cleanups = new Set<() => void>();
    const context: IFakeContext = {
        pages: () => [...list],
        waitForEvent: (event, { timeout }) =>
            new Promise<IFakePage>((resolve, reject) => {
                const cleanup = () => {
                    clearTimeout(timer);
                    emitter.off(event, onEvent);
                    cleanups.delete(cleanup);
                };
                const timer = setTimeout(() => {
                    cleanup();
                    reject(new Error(`Timed out waiting for ${event}`));
                }, timeout);
                const onEvent = (page: IFakePage) => {
                    cleanup();
                    resolve(page);
                };
                cleanups.add(cleanup);
                emitter.once(event, onEvent);
            }),
        addPage: (page) => {
            list.push(page);
            emitter.emit('page', page);
        },
        dispose: () => {
            for (const cleanup of [...cleanups]) {
                cleanup();
            }
            emitter.removeAllListeners();
        },
    };
    activeContexts.push(context);
    return context;
}

function createFakePage(context: IFakeContext, id: string, waitBehavior: (page: IFakePage) => Promise<void>): IFakePage {
    let closed = false;
    const page: IFakePage = {
        id,
        isClosed: () => closed,
        context: () => context,
        waitForSelector: () => waitBehavior(page),
        close: () => {
            closed = true;
        },
    };
    return page;
}

describe('waitForMountedShellPage', () => {
    it('returns the initial page immediately when the shell mounts normally', async () => {
        const webview = new EventEmitter();
        const context = createFakeContext();
        const page = createFakePage(context, 'initial', async () => {});
        context.addPage(page);

        const mounted = await waitForMountedShellPage(webview, page, '.app-shell-root', 1_000);
        expect(mounted).toBe(page);
    });

    it('switches to a replacement page when the initial WebView closes mid-wait on Activity relaunch', async () => {
        const webview = new EventEmitter();
        const context = createFakeContext();
        const replacement = createFakePage(context, 'relaunched', async () => {});
        const initial = createFakePage(context, 'initial', async (self) => {
            self.close();
            queueMicrotask(() => context.addPage(replacement));
            throw new Error('page.waitForSelector: Target page, context or browser has been closed');
        });
        context.addPage(initial);

        const mounted = await waitForMountedShellPage(webview, initial, '.app-shell-root', 1_000);
        expect(mounted).toBe(replacement);
    });

    it('picks an already-open replacement page from the context without waiting for another event', async () => {
        const webview = new EventEmitter();
        const context = createFakeContext();
        const initial = createFakePage(context, 'initial', async () => {
            throw new Error('should not wait on closed page');
        });
        initial.close();
        const replacement = createFakePage(context, 'relaunched', async () => {});
        context.addPage(initial);
        context.addPage(replacement);

        const mounted = await waitForMountedShellPage(webview, initial, '.app-shell-root', 1_000);
        expect(mounted).toBe(replacement);
    });

    it('fails fast when the Android WebView process closes while waiting for a replacement page', async () => {
        const webview = new EventEmitter();
        const context = createFakeContext();
        const initial = createFakePage(context, 'initial', async (self) => {
            self.close();
            setTimeout(() => webview.emit('close'), 10);
            throw new Error('page.waitForSelector: Target page, context or browser has been closed');
        });
        context.addPage(initial);

        await expect(waitForMountedShellPage(webview, initial, '.app-shell-root', 5_000)).rejects.toThrow(
            'Android WebView closed while waiting for replacement page',
        );
    });

    it('propagates immediately when the Android WebView process already closed before waitForSelector fails', async () => {
        const webview = new EventEmitter();
        const context = createFakeContext();
        const initial = createFakePage(context, 'initial', async (self) => {
            self.close();
            webview.emit('close');
            throw new Error('page.waitForSelector: Target page, context or browser has been closed');
        });
        context.addPage(initial);

        await expect(waitForMountedShellPage(webview, initial, '.app-shell-root', 5_000)).rejects.toThrow(
            'Target page, context or browser has been closed',
        );
    });

    it('rethrows selector timeouts on a live page without retrying', async () => {
        const webview = new EventEmitter();
        const context = createFakeContext();
        let calls = 0;
        const page = createFakePage(context, 'initial', async () => {
            calls += 1;
            throw new Error('Timeout 1000ms exceeded');
        });
        context.addPage(page);

        await expect(waitForMountedShellPage(webview, page, '.app-shell-root', 1_000)).rejects.toThrow('Timeout 1000ms exceeded');
        expect(calls).toBe(1);
    });
});

describe('attachAndroidWebViewPage', () => {
    it('fails fast when the Android WebView closes before page() resolves', async () => {
        const webview = Object.assign(new EventEmitter(), {
            pkg: () => 'com.evbviewer.app',
            pid: () => 42,
            page: () => new Promise(() => {}),
        });
        queueMicrotask(() => webview.emit('close'));
        await expect(attachAndroidWebViewPage(webview, 'emulator-5554', 5_000)).rejects.toThrow(
            'Android WebView closed during attachment: emulator-5554 com.evbviewer.app (pid 42)',
        );
    });

    it('times out when WebView page() never resolves', async () => {
        const webview = Object.assign(new EventEmitter(), {
            pkg: () => 'com.evbviewer.app',
            pid: () => 42,
            page: () => new Promise(() => {}),
        });
        await expect(attachAndroidWebViewPage(webview, 'emulator-5554', 20)).rejects.toThrow('Android WebView attachment timed out');
    });
});
