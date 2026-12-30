import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { nextTick, ref } from 'vue';
import { usePageDragDrop } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePageDragDrop';
import { setBrowserPlatformApi } from '@app/utils/platform';
import { requireDocumentRef } from '@contracts/documentRef';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { toastDescriptionContaining } from '@tests/helpers/toastDescription';

const localeTranslator = vi.hoisted(() => ({ translate: (key: string): string => key }));
vi.mock('@app/composables/useTypedI18n', () => ({ useTypedI18n: () => ({ t: (key: string) => localeTranslator.translate(key) }) }));
const toastAddMock = vi.fn();

function createDropEvent(paths: string[]) {
    const files = paths.map((path, index) => {
        const file = new File([], `file-${index}`);
        Object.defineProperty(file, 'path', { value: path });
        return file;
    });
    const event = new Event('drop');
    Object.defineProperty(event, 'dataTransfer', { value: { files } });
    Object.defineProperty(event, 'preventDefault', { value: vi.fn() });
    return event as DragEvent;
}

function createDragEventTarget() {
    const windowTarget = new EventTarget();
    const body = {
        style: {
            cursor: '',
            userSelect: '',
        },
    };
    class MockHTMLElement {
        public scrollHeight = 0;
        public clientHeight = 0;
        public scrollTop = 0;

        public closest() {
            return null;
        }
    }
    const container = new MockHTMLElement();
    vi.stubGlobal('window', windowTarget);
    vi.stubGlobal('document', {
        body,
        createElement: () => container,
    });
    vi.stubGlobal('HTMLElement', MockHTMLElement);
    vi.stubGlobal(
        'MouseEvent',
        class extends Event {
            public readonly button: number;
            public readonly buttons: number;
            public readonly clientX: number;
            public readonly clientY: number;
            public readonly shiftKey: boolean;
            public readonly metaKey: boolean;
            public readonly ctrlKey: boolean;

            public constructor(type: string, init: MouseEventInit = {}) {
                super(type);
                this.button = init.button ?? 0;
                this.buttons = init.buttons ?? 0;
                this.clientX = init.clientX ?? 0;
                this.clientY = init.clientY ?? 0;
                this.shiftKey = init.shiftKey ?? false;
                this.metaKey = init.metaKey ?? false;
                this.ctrlKey = init.ctrlKey ?? false;
            }
        },
    );

    return {
        body,
        container: document.createElement('div'),
        windowTarget,
    };
}

describe('usePageDragDrop', () => {
    beforeEach(() => {
        toastAddMock.mockClear();
        localeTranslator.translate = (key) => key;
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
        vi.stubGlobal('useToast', () => ({ add: toastAddMock }));
    });

    afterEach(() => {
        setBrowserPlatformApi(null);
        vi.unstubAllGlobals();
    });

    it('cancels and releases a pending drop when rewritten pages replace its source', async () => {
        let finishRegistration!: (paths: Array<ReturnType<typeof requireDocumentRef>>) => void;
        const cleanupFile = vi.fn(async () => {});
        const pickerRegisterFilesForOpen = () =>
            new Promise<Array<ReturnType<typeof requireDocumentRef>>>((resolve) => {
                finishRegistration = resolve;
            });
        setBrowserPlatformApi(
            createPlatformApiFixture({
                backend: 'browser',
                overrides: {
                    documentPicker: { registerFilesForOpen: pickerRegisterFilesForOpen },
                    documentWorkingCopy: { cleanupFile },
                },
            }),
        );
        let source = {};
        const onExternalFileDrop = vi.fn();
        const dragDrop = usePageDragDrop({
            containerRef: ref(null),
            totalPages: ref(4),
            getDocumentSource: () => source,
            onReorder: vi.fn(),
            onExternalFileDrop,
        });
        dragDrop.dropInsertIndex.value = 2;
        const drop = dragDrop.handleExternalDrop(createDropEvent(['/docs/insert.pdf']));
        source = {};
        finishRegistration([requireDocumentRef('/docs/insert.pdf')]);
        await drop;
        expect(onExternalFileDrop).not.toHaveBeenCalled();
        expect(cleanupFile).toHaveBeenCalledWith('/docs/insert.pdf');
        expect(toastAddMock).toHaveBeenCalledWith(expect.objectContaining({ description: 'errors.pageOps.dropCancelled' }));
    });

    it('registers external dropped paths through the split picker capability', async () => {
        const pickerRegisterFilesForOpen = async (files: File[]) =>
            files.flatMap(({ name }) =>
                name === 'file-0'
                    ? [requireDocumentRef('/docs/a.pdf'), requireDocumentRef('/docs/readme.txt')]
                    : [requireDocumentRef('/docs/b.png'), requireDocumentRef('/docs/a.pdf')],
            );
        setBrowserPlatformApi(
            createPlatformApiFixture({
                backend: 'browser',
                overrides: { documentPicker: { registerFilesForOpen: pickerRegisterFilesForOpen } },
            }),
        );

        const onExternalFileDrop = vi.fn();
        const dragDrop = usePageDragDrop({
            getDocumentSource: () => null,
            containerRef: ref(null),
            totalPages: ref(7),
            selectedPages: ref([]),
            onReorder: vi.fn(),
            onExternalFileDrop,
        });
        dragDrop.dropInsertIndex.value = 3;

        await dragDrop.handleExternalDrop(createDropEvent(['/ignored/a.pdf', '/ignored/b.png']));

        expect(onExternalFileDrop).toHaveBeenCalledWith(3, ['/docs/a.pdf', '/docs/b.png']);
    });

    it('reports failed page-insert registration and inserts remaining valid files', async () => {
        const registerFilesForOpen = vi.fn(async (files: Array<{ name: string }>) => {
            if (files[0]?.name === 'file-0') {
                throw new Error('page ingestion failed');
            }
            return [requireDocumentRef('/docs/b.png')];
        });
        setBrowserPlatformApi(
            createPlatformApiFixture({
                backend: 'browser',
                overrides: { documentPicker: { registerFilesForOpen } },
            }),
        );

        const onExternalFileDrop = vi.fn();
        const dragDrop = usePageDragDrop({
            getDocumentSource: () => null,
            containerRef: ref(null),
            totalPages: ref(7),
            selectedPages: ref([]),
            onReorder: vi.fn(),
            onExternalFileDrop,
        });
        dragDrop.dropInsertIndex.value = 3;

        await dragDrop.handleExternalDrop(createDropEvent(['/ignored/a.pdf', '/ignored/b.png']));

        expect(toastAddMock).toHaveBeenCalledWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.open',
                description: toastDescriptionContaining('page ingestion failed'),
            }),
        );
        expect(onExternalFileDrop).toHaveBeenCalledWith(3, ['/docs/b.png']);
    });

    it('flushes the mouseup position before committing a page reorder', async () => {
        const { container, windowTarget } = createDragEventTarget();
        const onReorder = vi.fn();
        const dragDrop = usePageDragDrop({
            getDocumentSource: () => null,
            containerRef: ref(container),
            totalPages: ref(3),
            selectedPages: ref([]),
            resolveDropIndex: (clientY) => (clientY >= 100 ? 3 : 1),
            onReorder,
        });

        dragDrop.handleMouseDown(
            new MouseEvent('mousedown', {
                button: 0,
                clientX: 0,
                clientY: 0,
            }),
            1,
        );
        await nextTick();
        windowTarget.dispatchEvent(
            new MouseEvent('mousemove', {
                buttons: 1,
                clientX: 20,
                clientY: 10,
            }),
        );
        windowTarget.dispatchEvent(
            new MouseEvent('mouseup', {
                buttons: 0,
                clientX: 20,
                clientY: 100,
            }),
        );

        expect(onReorder).toHaveBeenCalledExactlyOnceWith([2, 3, 1]);
    });
});
