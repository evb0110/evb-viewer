import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { delay } from 'es-toolkit/promise';
import { useExternalFileDrop } from '@app/modules/workspace-shell/composables/useExternalFileDrop';
import { requireDocumentRef } from '@contracts/documentRef';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { readToastDescription, toastDescriptionContaining } from '@tests/helpers/toastDescription';

type TCapturedListener = (event: DragEvent) => void;

interface ICapturedListeners {
    dragover?: TCapturedListener;
    drop?: TCapturedListener;
}

let capturedListeners: ICapturedListeners = {};
const toastAddMock = vi.fn();
const browserDocumentStoreMock = vi.hoisted(() => ({
    registerFileWithOwnership: vi.fn(),
    onDocumentRecordRemoved: vi.fn(() => () => {}),
}));
const cleanupFileMock = vi.hoisted(() => vi.fn(async (_path: string) => {}));

vi.mock('@app/platform/browserDocumentStore', () => ({ browserDocumentStore: browserDocumentStoreMock }));
function createTestElectronApi(overrides: Parameters<typeof createElectronPlatformApiFixture>[0] = {}) {
    return createElectronPlatformApiFixture({
        ...overrides,
        documentWorkingCopy: {
            ...overrides.documentWorkingCopy,
            cleanupFile: cleanupFileMock,
        },
    });
}
const platformApi = createTestElectronApi();
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => (typeof window !== 'undefined' && window.electronAPI ? window.electronAPI : platformApi),
    isBrowserPlatformActive: () => !(typeof window !== 'undefined' && Boolean(window.electronAPI)),
}));

vi.mock('@vueuse/core', () => ({
    useEventListener: vi.fn((_target: unknown, event: string, listener: TCapturedListener) => {
        if (event === 'dragover' || event === 'drop') {
            capturedListeners[event] = listener;
        }

        return () => {
            if (event === 'dragover') {
                delete capturedListeners.dragover;
            }

            if (event === 'drop') {
                delete capturedListeners.drop;
            }
        };
    }),
}));

function createDragEvent(paths: string[], types: string[] = ['Files'], options: { defaultPrevented?: boolean } = {}) {
    const files = paths.map((path, index) => {
        const file = new File([], `file-${index}`);
        Object.defineProperty(file, 'path', {
            configurable: true,
            value: path,
        });
        return file;
    });
    const event = new Event('drop', { cancelable: true });
    Object.defineProperties(event, {
        dataTransfer: {
            configurable: true,
            value: {
                types,
                files,
                dropEffect: 'none',
            },
        },
        defaultPrevented: {
            configurable: true,
            value: options.defaultPrevented ?? false,
        },
        preventDefault: {
            configurable: true,
            value: vi.fn(),
        },
        stopPropagation: {
            configurable: true,
            value: vi.fn(),
        },
    });

    // The drop handler only consumes this small Electron DataTransfer shim.
    return event as DragEvent;
}

async function flushDropQueue() {
    await Promise.resolve();
    await Promise.resolve();
    await delay(0);
}

describe('useExternalFileDrop', () => {
    beforeEach(() => {
        capturedListeners = {};
        toastAddMock.mockClear();
        browserDocumentStoreMock.registerFileWithOwnership.mockReset();
        cleanupFileMock.mockClear();
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
        vi.stubGlobal('useToast', () => ({ add: toastAddMock }));
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('opens supported dropped files', async () => {
        const openPathsInAppropriateTab = vi.fn(async (_paths: string[]) => {});
        const pickerRegisterFilesForOpen = vi.fn(async (files: Array<{ name: string }>) =>
            files.map((file) => (file.name === 'file-0' ? requireDocumentRef('/docs/a.pdf') : requireDocumentRef('/docs/b.djvu'))),
        );

        vi.stubGlobal('window', {
            ...globalThis,
            electronAPI: createTestElectronApi({ documentPicker: { registerFilesForOpen: pickerRegisterFilesForOpen } }),
        });

        useExternalFileDrop({ openPathsInAppropriateTab });
        capturedListeners.drop?.(createDragEvent(['/docs/a.pdf', '/docs/b.djvu']));

        await flushDropQueue();

        expect(openPathsInAppropriateTab).toHaveBeenCalledWith(['/docs/a.pdf', '/docs/b.djvu']);
        expect(pickerRegisterFilesForOpen).toHaveBeenCalledTimes(2);
    });

    it.each([
        {
            error: new Error('ingestion failed'),
            reason: 'errors.file.openDescription',
        },
    ])('reports $reason for failed registration and opens remaining valid files', async ({ error, reason }) => {
        const openPathsInAppropriateTab = vi.fn(async (_paths: string[]) => {});
        const registerFilesForOpen = vi.fn(async (files: Array<{ name: string }>) => {
            if (files[0]?.name === 'file-0') {
                throw error;
            }
            return [requireDocumentRef('/docs/b.pdf')];
        });

        vi.stubGlobal('window', {
            ...globalThis,
            electronAPI: createTestElectronApi({ documentPicker: { registerFilesForOpen } }),
        });

        useExternalFileDrop({ openPathsInAppropriateTab });
        capturedListeners.drop?.(createDragEvent(['/docs/a.pdf', '/docs/b.pdf']));

        await flushDropQueue();

        expect(toastAddMock).toHaveBeenCalledWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.open',
                description: toastDescriptionContaining(reason),
            }),
        );
        expect(readToastDescription(toastAddMock.mock.calls[0]?.[0]?.description)).not.toContain(error.message);
        expect(openPathsInAppropriateTab).toHaveBeenCalledWith(['/docs/b.pdf']);
    });

    it('releases newly owned browser refs when registration finishes after cleanup', async () => {
        let releaseRegistration!: (value: { ref: ReturnType<typeof requireDocumentRef>; created: boolean }) => void;
        const registration = new Promise<{
            ref: ReturnType<typeof requireDocumentRef>;
            created: boolean;
        }>((resolve) => {
            releaseRegistration = resolve;
        });
        browserDocumentStoreMock.registerFileWithOwnership.mockReturnValue(registration);
        const openPathsInAppropriateTab = vi.fn(async (_paths: string[]) => {});

        vi.stubGlobal('window', undefined);
        const { cleanup } = useExternalFileDrop({ openPathsInAppropriateTab });
        capturedListeners.drop?.(createDragEvent(['/docs/a.pdf']));
        await vi.waitFor(() => expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenCalledTimes(1));
        cleanup();
        releaseRegistration({
            ref: requireDocumentRef('/docs/a.pdf'),
            created: true,
        });
        await flushDropQueue();

        expect(openPathsInAppropriateTab).not.toHaveBeenCalled();
        expect(cleanupFileMock).toHaveBeenCalledTimes(1);
        expect(cleanupFileMock).toHaveBeenCalledWith('/docs/a.pdf');
    });

    it('releases only newly owned refs after a callback failure', async () => {
        browserDocumentStoreMock.registerFileWithOwnership
            .mockResolvedValueOnce({
                ref: requireDocumentRef('/docs/a.pdf'),
                created: true,
            })
            .mockResolvedValueOnce({
                ref: requireDocumentRef('/docs/recent.pdf'),
                created: false,
            });
        const openPathsInAppropriateTab = vi.fn(async () => {
            throw new Error('open failed');
        });

        vi.stubGlobal('window', undefined);
        useExternalFileDrop({ openPathsInAppropriateTab });
        capturedListeners.drop?.(createDragEvent(['/docs/a.pdf', '/docs/recent.pdf']));
        await flushDropQueue();

        expect(cleanupFileMock).toHaveBeenCalledTimes(1);
        expect(cleanupFileMock).toHaveBeenCalledWith('/docs/a.pdf');
    });
});
