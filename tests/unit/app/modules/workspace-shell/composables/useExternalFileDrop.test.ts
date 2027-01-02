import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { delay } from 'es-toolkit/promise';
import { useExternalFileDrop } from '@app/modules/workspace-shell/composables/useExternalFileDrop';
import { requireDocumentRef } from '@contracts/documentRef';
import { createPlatformApiFixture, type TPlatformApiFixtureOverrides } from '@tests/helpers/createPlatformApiFixture';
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
function createTestElectronApi(overrides: TPlatformApiFixtureOverrides = {}) {
    return createPlatformApiFixture({
        overrides: {
            ...overrides,
            documentWorkingCopy: {
                ...overrides.documentWorkingCopy,
                cleanupFile: cleanupFileMock,
            },
        },
    });
}
const platformApi = createTestElectronApi();
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => platformApi,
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

function createDragEvent(
    paths: string[],
    types: string[] = ['Files'],
    options: { defaultPrevented?: boolean; uriList?: string; fileNames?: string[]; fileTypes?: string[] } = {},
) {
    const files = paths.map((path, index) => {
        const file = new File([], options.fileNames?.[index] ?? `file-${index}`, {
            type: options.fileTypes?.[index] ?? '',
        });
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
                getData: (type: string) => (type === 'text/uri-list' ? (options.uriList ?? '') : ''),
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
        browserDocumentStoreMock.registerFileWithOwnership.mockImplementation(async (file: { name: string }) => ({
            ref: file.name === 'file-0' ? requireDocumentRef('/docs/a.pdf') : requireDocumentRef('/docs/b.djvu'),
            created: false,
        }));

        useExternalFileDrop({ openPathsInAppropriateTab });
        capturedListeners.drop?.(createDragEvent(['/docs/a.pdf', '/docs/b.djvu']));

        await flushDropQueue();

        expect(openPathsInAppropriateTab).toHaveBeenCalledWith(['/docs/a.pdf', '/docs/b.djvu']);
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenCalledTimes(2);
    });

    it.each([
        {
            error: new Error('ingestion failed'),
            reason: 'errors.file.openDescription',
        },
    ])('reports $reason for failed registration and opens remaining valid files', async ({ error, reason }) => {
        const openPathsInAppropriateTab = vi.fn(async (_paths: string[]) => {});
        browserDocumentStoreMock.registerFileWithOwnership.mockImplementation(async (file: { name: string }) => {
            if (file.name === 'file-0') {
                throw error;
            }
            return {
                ref: requireDocumentRef('/docs/b.pdf'),
                created: false,
            };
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

    it('marks web-page and non-file URI image drops as unsaved while leaving OS file, PDF, and DjVu drops unmarked', async () => {
        const openPathsInAppropriateTab = vi.fn(async (_paths: string[]) => {});
        browserDocumentStoreMock.registerFileWithOwnership.mockResolvedValue({
            ref: requireDocumentRef('/docs/photo.jpg'),
            created: true,
        });

        useExternalFileDrop({ openPathsInAppropriateTab });

        // 1. Plain OS file drop (macOS/Windows)
        capturedListeners.drop?.(createDragEvent(['/docs/photo.jpg'], ['Files'], { fileNames: ['photo.jpg'] }));
        await flushDropQueue();
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenLastCalledWith(expect.any(File));

        // 2. Linux file-manager drop with file:// URI list
        capturedListeners.drop?.(
            createDragEvent(['/docs/photo.jpg'], ['Files', 'text/uri-list'], {
                fileNames: ['photo.jpg'],
                uriList: '# comment\nfile:///home/reader/photo.jpg\r\n',
            }),
        );
        await flushDropQueue();
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenLastCalledWith(expect.any(File));

        // 3. Image dragged from a web page (text/html + Files)
        capturedListeners.drop?.(createDragEvent(['/tmp/web.png'], ['text/html', 'Files'], { fileNames: ['web.png'] }));
        await flushDropQueue();
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenLastCalledWith(expect.any(File), { unsaved: true });

        // 4. Extensionless image dragged from a web page with image/png MIME type
        capturedListeners.drop?.(
            createDragEvent(['/tmp/image'], ['text/html', 'Files'], { fileNames: ['image'], fileTypes: ['image/png'] }),
        );
        await flushDropQueue();
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenLastCalledWith(expect.any(File), { unsaved: true });

        // 5. Non-file URI image drop (https://)
        capturedListeners.drop?.(
            createDragEvent(['/tmp/web.png'], ['text/uri-list', 'Files'], {
                fileNames: ['web.png'],
                uriList: 'https://example.com/photo.png\r\n',
            }),
        );
        await flushDropQueue();
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenLastCalledWith(expect.any(File), { unsaved: true });

        // 6. PDF and DjVu drops with text/html must NOT be marked unsaved (even with image/vnd.djvu MIME)
        capturedListeners.drop?.(createDragEvent(['/tmp/doc.pdf'], ['text/html', 'Files'], { fileNames: ['doc.pdf'] }));
        await flushDropQueue();
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenLastCalledWith(expect.any(File));

        capturedListeners.drop?.(
            createDragEvent(['/tmp/scan.djvu'], ['text/html', 'Files'], {
                fileNames: ['scan.djvu'],
                fileTypes: ['image/vnd.djvu'],
            }),
        );
        await flushDropQueue();
        expect(browserDocumentStoreMock.registerFileWithOwnership).toHaveBeenLastCalledWith(expect.any(File));
    });
});
