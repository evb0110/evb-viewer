import {describe, expect, it, vi, afterEach} from 'vitest';
import {
    BROWSER_EXTENSION_OPEN_NATIVELY_MESSAGE,
    createBrowserExtensionViewerUrl,
    readBrowserExtensionDocumentUrl,
    removeBrowserExtensionDocumentUrl,
    stripBrowserExtensionOuterQueryParam,
} from '@contracts/browserExtensionLaunch';

type TServiceWorkerMessageListener = (
    message: unknown,
    sender: {id?: string; tab?: {id?: number}},
    sendResponse: (res: boolean) => void,
) => boolean;

const SERVICE_WORKER_MODULE = ['..', '..', '..', 'packages', 'chrome-extension', 'src', 'serviceWorker'].join('/');

describe('browserExtensionLaunch URL query boundary', () => {
    it('ignores evbWindowId embedded inside the raw ?file= document URL without re-encoding', () => {
        const viewerUrl = 'chrome-extension://evb-test/index.html?file=https://host.example/report.pdf?sig=a%2Fb&evbWindowId=42';
        const result = stripBrowserExtensionOuterQueryParam(viewerUrl, 'evbWindowId');

        expect(result).toEqual({
            value: null,
            nextUrl: viewerUrl,
        });
        expect(readBrowserExtensionDocumentUrl(result.nextUrl)).toBe('https://host.example/report.pdf?sig=a%2Fb&evbWindowId=42');
    });

    it('reads and strips outer evbWindowId while keeping the raw ?file= suffix byte-for-byte', () => {
        const viewerUrl = 'chrome-extension://evb-test/index.html?evbWindowId=7&file=https://host.example/report.pdf?sig=a%2Fb%23page=3';
        const result = stripBrowserExtensionOuterQueryParam(viewerUrl, 'evbWindowId');

        expect(result).toEqual({
            value: '7',
            nextUrl: 'chrome-extension://evb-test/index.html?file=https://host.example/report.pdf?sig=a%2Fb%23page=3',
        });
        expect(readBrowserExtensionDocumentUrl(result.nextUrl)).toBe('https://host.example/report.pdf?sig=a%2Fb#page=3');
    });

    it('round-trips create/remove around fragment-bearing URLs including encoded hashes in the path', () => {
        const docUrl = 'https://host.example/docs/file.pdf?a=1&b=2#page=9';
        const viewerUrl = createBrowserExtensionViewerUrl('chrome-extension://evb-test/open.html', docUrl);
        expect(readBrowserExtensionDocumentUrl(viewerUrl)).toBe(docUrl);
        expect(removeBrowserExtensionDocumentUrl(viewerUrl)).toBe('chrome-extension://evb-test/index.html');

        const encodedHashUrl = 'https://host.example/docs/Q%23A.pdf#page=9';
        const encodedViewerUrl = createBrowserExtensionViewerUrl('chrome-extension://evb-test/open.html', encodedHashUrl);
        expect(readBrowserExtensionDocumentUrl(encodedViewerUrl)).toBe(encodedHashUrl);
    });
});

describe('Chrome extension serviceWorker openNatively rollback', () => {
    afterEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    it('rolls back session storage and DNR session rule when chrome.tabs.update throws', async () => {
        let onMessage: TServiceWorkerMessageListener | undefined;
        const storageData = new Map<string, unknown>();
        const updateSessionRules = vi.fn(async () => undefined);
        let storagePresentBeforeUpdate = false;
        let rulesInstalledBeforeUpdate = false;
        const tabsUpdate = vi.fn(async () => {
            storagePresentBeforeUpdate = storageData.get('nativeDocumentTab:12') === 'https://papers.example/book.pdf';
            rulesInstalledBeforeUpdate = updateSessionRules.mock.calls.length === 1;
            throw new Error('No tab with id: 12');
        });

        vi.stubGlobal('chrome', {
            runtime: {
                id: 'ext-id',
                getURL: (p: string) => `chrome-extension://ext-id/${p}`,
                onInstalled: {addListener: vi.fn()},
                onMessage: {
                    addListener: (fn: TServiceWorkerMessageListener) => {
                        onMessage = fn;
                    },
                },
            },
            action: {onClicked: {addListener: vi.fn()}},
            webNavigation: {
                onBeforeNavigate: {addListener: vi.fn()},
                onCommitted: {addListener: vi.fn()},
            },
            tabs: {
                create: vi.fn(),
                update: tabsUpdate,
                onRemoved: {addListener: vi.fn()},
            },
            storage: {
                session: {
                    get: vi.fn(async (key: string) => ({[key]: storageData.get(key)})),
                    set: vi.fn(async (entries: Record<string, unknown>) => {
                        for (const [key, value] of Object.entries(entries)) {
                            storageData.set(key, value);
                        }
                    }),
                    remove: vi.fn(async (key: string) => {
                        storageData.delete(key);
                    }),
                },
            },
            declarativeNetRequest: {
                getDynamicRules: vi.fn(async () => []),
                updateDynamicRules: vi.fn(async () => undefined),
                updateSessionRules,
            },
            extension: {isAllowedFileSchemeAccess: vi.fn(async () => false)},
        });

        await import(/* @vite-ignore */ SERVICE_WORKER_MODULE);
        expect(onMessage).toBeDefined();

        const reply = await new Promise<boolean>((resolve) => {
            const keptAlive = onMessage!(
                {type: BROWSER_EXTENSION_OPEN_NATIVELY_MESSAGE, url: 'https://papers.example/book.pdf'},
                {id: 'ext-id', tab: {id: 12}},
                resolve,
            );
            expect(keptAlive).toBe(true);
        });

        expect(reply).toBe(false);
        expect(tabsUpdate).toHaveBeenCalledExactlyOnceWith(12, {url: 'https://papers.example/book.pdf'});
        expect(storagePresentBeforeUpdate).toBe(true);
        expect(rulesInstalledBeforeUpdate).toBe(true);
        expect(storageData.has('nativeDocumentTab:12')).toBe(false);
        expect(updateSessionRules).toHaveBeenCalledTimes(2);
        expect(updateSessionRules).toHaveBeenNthCalledWith(1, {
            removeRuleIds: [12],
            addRules: [expect.objectContaining({id: 12, action: {type: 'allow'}})],
        });
        expect(updateSessionRules).toHaveBeenNthCalledWith(2, {
            removeRuleIds: [12],
            addRules: [],
        });
    });

    it('rolls back session storage when updateSessionRules throws during setNativeTab', async () => {
        let onMessage: TServiceWorkerMessageListener | undefined;
        const storageData = new Map<string, unknown>();
        let storagePresentBeforeRuleFailure = false;
        const updateSessionRules = vi.fn(async () => {
            storagePresentBeforeRuleFailure = storageData.get('nativeDocumentTab:19') === 'https://papers.example/book.pdf';
            throw new Error('DNR session limit');
        });
        const tabsUpdate = vi.fn(async () => undefined);

        vi.stubGlobal('chrome', {
            runtime: {
                id: 'ext-id',
                getURL: (p: string) => `chrome-extension://ext-id/${p}`,
                onInstalled: {addListener: vi.fn()},
                onMessage: {
                    addListener: (fn: TServiceWorkerMessageListener) => {
                        onMessage = fn;
                    },
                },
            },
            action: {onClicked: {addListener: vi.fn()}},
            webNavigation: {
                onBeforeNavigate: {addListener: vi.fn()},
                onCommitted: {addListener: vi.fn()},
            },
            tabs: {
                create: vi.fn(),
                update: tabsUpdate,
                onRemoved: {addListener: vi.fn()},
            },
            storage: {
                session: {
                    get: vi.fn(async (key: string) => ({[key]: storageData.get(key)})),
                    set: vi.fn(async (entries: Record<string, unknown>) => {
                        for (const [key, value] of Object.entries(entries)) {
                            storageData.set(key, value);
                        }
                    }),
                    remove: vi.fn(async (key: string) => {
                        storageData.delete(key);
                    }),
                },
            },
            declarativeNetRequest: {
                getDynamicRules: vi.fn(async () => []),
                updateDynamicRules: vi.fn(async () => undefined),
                updateSessionRules,
            },
            extension: {isAllowedFileSchemeAccess: vi.fn(async () => false)},
        });

        await import(/* @vite-ignore */ SERVICE_WORKER_MODULE);

        const reply = await new Promise<boolean>((resolve) => {
            onMessage!(
                {type: BROWSER_EXTENSION_OPEN_NATIVELY_MESSAGE, url: 'https://papers.example/book.pdf'},
                {id: 'ext-id', tab: {id: 19}},
                resolve,
            );
        });

        expect(reply).toBe(false);
        expect(storagePresentBeforeRuleFailure).toBe(true);
        expect(updateSessionRules).toHaveBeenCalledExactlyOnceWith({
            removeRuleIds: [19],
            addRules: [expect.objectContaining({id: 19, action: {type: 'allow'}})],
        });
        expect(tabsUpdate).not.toHaveBeenCalled();
        expect(storageData.has('nativeDocumentTab:19')).toBe(false);
    });
});
