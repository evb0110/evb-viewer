import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import type { IRecentFile } from '@contracts/shared';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireEpochMs } from '@contracts/timestamps';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { installNuxtStateTestStubs } from '@tests/unit/app/composables/installNuxtStateTestStubs';
import { BROWSER_RECENT_FILES_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';

const cookieStore = new Map<string, ReturnType<typeof ref>>();
const stateStore = new Map<string, ReturnType<typeof ref>>();
const routePath = ref('/');
const browserRecentFilesGet = vi.fn<() => Promise<IRecentFile[]>>();
const browserRecentFilesRemove = vi.fn<(path: string) => Promise<void>>();
const browserRecentFilesClear = vi.fn<() => Promise<void>>();
const browserRecentFilesRemoveIfMissing = vi.fn<(path: string) => Promise<boolean>>();
const toastAdd = vi.fn();
const browserStorage = new Map<string, string>();
const browserPlatformApi = createPlatformApiFixture({
    backend: 'browser',
    overrides: {
        documentRecentFiles: {
            recentFiles: {
                get: browserRecentFilesGet,
                remove: browserRecentFilesRemove,
                removeIfMissing: browserRecentFilesRemoveIfMissing,
                clear: browserRecentFilesClear,
            },
        },
    },
});

function recentFile(path: string, timestamp = 1): IRecentFile {
    const fileName = path.split('/').at(-1) ?? path;

    return {
        originalPath: requireDocumentRef(path),
        fileName,
        timestamp: requireEpochMs(timestamp),
        fileSize: timestamp * 42,
    };
}

function installRecentFilesStubs() {
    installNuxtStateTestStubs(cookieStore, stateStore);
    vi.stubGlobal('useRoute', () => ({ path: routePath.value }));
    vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
    vi.stubGlobal('useToast', () => ({ add: toastAdd }));
    vi.stubGlobal('onMounted', (_callback: () => void) => undefined);
}

describe('useRecentFiles', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        vi.useRealTimers();
    });

    beforeEach(async () => {
        vi.resetModules();
        vi.clearAllMocks();
        vi.useRealTimers();
        cookieStore.clear();
        stateStore.clear();
        browserStorage.clear();
        vi.stubGlobal('window', {
            localStorage: {
                getItem: (key: string) => browserStorage.get(key) ?? null,
                clear: () => browserStorage.clear(),
                removeItem: (key: string) => browserStorage.delete(key),
                setItem: (key: string, value: string) => browserStorage.set(key, value),
            },
        });
        vi.stubGlobal('document', {
            get cookie() {
                return '';
            },
            set cookie(_value: string) {},
        });
        routePath.value = '/';
        browserRecentFilesGet.mockResolvedValue([]);
        browserRecentFilesRemove.mockResolvedValue();
        browserRecentFilesClear.mockResolvedValue();
        browserRecentFilesRemoveIfMissing.mockResolvedValue(false);
        installRecentFilesStubs();
        const { setBrowserPlatformApi } = await import('@app/utils/platform');
        setBrowserPlatformApi(browserPlatformApi);
    });

    it('removes recent files through the split recent-files capability', async () => {
        const file = recentFile('browser://documents/remove-me.pdf');
        browserRecentFilesGet.mockResolvedValue([recentFile('browser://documents/remaining.pdf', 2)]);

        const { useRecentFiles } = await import('@app/composables/useRecentFiles');
        const { recentFiles, removeRecentFile } = useRecentFiles();

        await removeRecentFile(file);

        expect(browserRecentFilesRemove).toHaveBeenCalledWith('browser://documents/remove-me.pdf');
        expect(browserRecentFilesGet).toHaveBeenCalledOnce();
        expect(recentFiles.value).toEqual([expect.objectContaining({ originalPath: 'browser://documents/remaining.pdf' })]);
    });

    it('drops a Recent file that is gone and tells the user, before any open starts', async () => {
        browserRecentFilesGet.mockResolvedValue([
            recentFile('browser://documents/gone.pdf', 2),
            recentFile('browser://documents/kept.pdf', 1),
        ]);
        browserRecentFilesRemoveIfMissing.mockImplementation(async (path) => path === 'browser://documents/gone.pdf');
        const { useRecentFiles } = await import('@app/composables/useRecentFiles');
        const { recentFiles, loadRecentFiles, forgetRecentFileIfMissing } = useRecentFiles();
        await loadRecentFiles();

        await expect(forgetRecentFileIfMissing(requireDocumentRef('browser://documents/kept.pdf'))).resolves.toBe(false);
        expect(toastAdd).not.toHaveBeenCalled();
        await expect(forgetRecentFileIfMissing(requireDocumentRef('browser://documents/gone.pdf'))).resolves.toBe(true);

        expect(recentFiles.value.map((file) => file.originalPath)).toEqual(['browser://documents/kept.pdf']);
        expect(toastAdd).toHaveBeenCalledWith({
            color: 'warning',
            icon: 'i-ph-warning',
            title: 'errors.recent.notFoundTitle',
            description: 'errors.recent.notFoundDescription:{"name":"gone.pdf"}',
        });
    });

    it('lets the open go on when it cannot tell whether a Recent file is gone', async () => {
        browserRecentFilesRemoveIfMissing.mockRejectedValue(new Error('storage unavailable'));
        const { useRecentFiles } = await import('@app/composables/useRecentFiles');

        await expect(useRecentFiles().forgetRecentFileIfMissing(requireDocumentRef('browser://documents/any.pdf'))).resolves.toBe(false);
        expect(toastAdd).not.toHaveBeenCalled();
    });

    it('marks a local browser snapshot as usable for startup paint', async () => {
        browserStorage.set(BROWSER_RECENT_FILES_STORAGE_KEY, JSON.stringify([recentFile('browser://documents/local', 11)]));

        const { useRecentFiles } = await import('@app/composables/useRecentFiles');
        const { hasUsableInitialSnapshot, isResolved, recentFiles } = useRecentFiles();

        expect(hasUsableInitialSnapshot.value).toBe(true);
        expect(isResolved.value).toBe(true);
        expect(recentFiles.value).toEqual([expect.objectContaining({ originalPath: 'browser://documents/local' })]);
    });
});
