import { describe, expect, it, vi } from 'vitest';

import { runBrowserDjvuConversion } from '@app/platform/browser-api/browserDjvuConversion';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { requireJobId } from '@contracts/shared';

vi.mock('@app/platform/browser-api/createDjvuWorkerFromPath', () => ({
    createDjvuWorkerFromPath: async () => ({ terminate: vi.fn() }),
    getDjvuWorkerPageSizes: async () => [{ width: 100, height: 100, dpi: 300 }],
}));
const events = vi.hoisted((): string[] => []);
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: async () => ({
        hold: { release: async () => void events.push('release'), keep: () => void events.push('keep') },
        output: new Blob(['%PDF']),
        report: {
            pageCount: 1,
            strategy: 'compact-djvu-aware',
            sourceTextNotPreserved: false,
            sourceTextLostPages: [],
            unresolvedBookmarks: 0,
        },
    }),
}));

describe('browser DjVu publication', () => {
    it('leaves a finished PDF with its host when its source changed or it cannot be stored', async () => {
        const create = (name: string, kind: 'output' | 'source') =>
            browserDocumentStore.createStoredDocument(name, new Uint8Array([1]), {
                kind,
                retention: 'transient',
                mimeType: kind === 'output' ? 'application/pdf' : 'image/vnd.djvu',
                saveKind: kind === 'output' ? 'pdf' : 'generic',
            });
        const source = await create('book.djvu', 'source');
        const output = await create('book.pdf', 'output');
        const convert = () => runBrowserDjvuConversion(source, output, { pdfStrategy: 'direct' }, [1]);
        const write = vi.spyOn(browserDocumentStore, 'write').mockRejectedValueOnce(new DOMException('full', 'QuotaExceededError'));
        const current = vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent');
        try {
            events.length = 0;
            current.mockRejectedValueOnce(new Error('The document changed'));
            expect(await convert()).toMatchObject({ success: false });
            expect(events).toEqual(['keep']);
            events.length = 0;
            expect(await convert()).toMatchObject({ success: false });
            expect(events).toEqual(['keep']);
            events.length = 0;
            expect(await convert()).toMatchObject({ success: true });
            expect(events).toEqual(['release']);
        } finally {
            write.mockRestore();
            current.mockRestore();
            await browserDocumentStore.remove(output).catch(() => undefined);
            await browserDocumentStore.remove(source).catch(() => undefined);
        }
    });

    it('persists the picked output file handle durably during conversion finalization before opening', async () => {
        const { fileHandleStore } = await import('@app/platform/browser/browserFileHandleStore');
        const { browserDocumentRefId } = await import('@app/platform/browser/browserDocumentRefs');
        const persisted = new Map<string, { handle: FileSystemFileHandle; name: string }>();
        const putSpy = vi.spyOn(fileHandleStore, 'put').mockImplementation(async (key, value) => {
            persisted.set(key, value);
        });
        const getSpy = vi.spyOn(fileHandleStore, 'get').mockImplementation(async (key) => persisted.get(key));
        const writtenChunks: Uint8Array[] = [];
        const saveHandle = {
            kind: 'file',
            name: 'converted-handle.pdf',
            getFile: async () => new File([Uint8Array.from(writtenChunks.flatMap((chunk) => [...chunk]))], 'converted-handle.pdf'),
            createWritable: async () => ({
                write: async (chunk: Blob) => {
                    writtenChunks.push(new Uint8Array(await chunk.arrayBuffer()));
                },
                close: async () => {},
                abort: async () => {},
            }),
        } as unknown as FileSystemFileHandle;
        const outputRef = await browserDocumentStore.createStoredDocument('converted-handle.pdf', new Uint8Array(), {
            mimeType: 'application/pdf',
            saveKind: 'pdf',
            kind: 'output',
            retention: 'transient',
            saveHandle,
        });
        const source = await browserDocumentStore.createStoredDocument('book.djvu', new Uint8Array([1]), {
            kind: 'source',
            retention: 'transient',
            mimeType: 'image/vnd.djvu',
            saveKind: 'generic',
        });
        try {
            const result = await runBrowserDjvuConversion(
                source,
                outputRef,
                {
                    jobId: requireJobId('djvu-handle-durable-persist'),
                    pdfStrategy: 'compact-djvu-aware',
                    preserveBookmarks: false,
                },
                [1],
            );

            expect(result).toMatchObject({ success: true });
            expect((await browserDocumentStore.requireEntry(outputRef)).retention).toBe('durable');
            expect(persisted.get(browserDocumentRefId(outputRef))?.handle).toBe(saveHandle);
        } finally {
            await browserDocumentStore.remove(outputRef).catch(() => undefined);
            putSpy.mockRestore();
            getSpy.mockRestore();
            await browserDocumentStore.remove(source).catch(() => undefined);
        }
    });

    it('checks write permission before opening a writable and keeps the hold when permission is refused', async () => {
        const createWritable = vi.fn();
        const saveHandle = {
            kind: 'file',
            name: 'denied.pdf',
            queryPermission: vi.fn(async () => 'prompt'),
            requestPermission: vi.fn(async () => 'denied'),
            createWritable,
        } as unknown as FileSystemFileHandle;
        const outputRef = await browserDocumentStore.createStoredDocument('denied.pdf', new Uint8Array(), {
            mimeType: 'application/pdf',
            saveKind: 'pdf',
            kind: 'output',
            retention: 'transient',
            saveHandle,
        });
        const source = await browserDocumentStore.createStoredDocument('book.djvu', new Uint8Array([1]), {
            kind: 'source',
            retention: 'transient',
            mimeType: 'image/vnd.djvu',
            saveKind: 'generic',
        });
        try {
            events.length = 0;
            const result = await runBrowserDjvuConversion(source, outputRef, { pdfStrategy: 'direct' }, [1]);
            expect(result).toMatchObject({ success: false });
            expect(createWritable).not.toHaveBeenCalled();
            expect(events).toEqual(['keep']);
        } finally {
            await browserDocumentStore.remove(outputRef).catch(() => undefined);
            await browserDocumentStore.remove(source).catch(() => undefined);
        }
    });
});
