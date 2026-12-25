import { beforeEach, describe, expect, it, vi } from 'vitest';
import * as v from 'valibot';
import { openDocumentDirectBatchArgs } from '@contracts/documentsPlatformFeatureSchemas';
import { NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { findSerializableErrorEnvelope } from '@contracts/serializableError';
import type * as DocumentDialogCommon from '@electron/features/documents/main/documentDialogCommon';

const mocks = vi.hoisted(() => ({
    openInputPaths: vi.fn(
        async (
            _paths: string[],
            _options?: {
                signal?: AbortSignal;
                forceCombine?: boolean;
                matchImagePageWidths?: boolean;
            },
            _owner?: unknown,
        ): Promise<unknown> => null,
    ),
    requireOpenPath: vi.fn((path: string, _owner?: unknown) => path),
    stat: vi.fn(),
}));

vi.mock('fs/promises', () => ({
    stat: (path: string) => mocks.stat(path),
}));
vi.mock('@electron/features/documents/main/openInputPaths.service', () => ({
    openInputPaths: (
        paths: string[],
        options?: {
            signal?: AbortSignal;
            forceCombine?: boolean;
            matchImagePageWidths?: boolean;
        },
        owner?: unknown,
    ) => mocks.openInputPaths(paths, options, owner),
}));
vi.mock('@electron/file-access/openPathCapabilities', () => ({
    allowOpenPath: vi.fn(),
    logRejectedOpenPath: vi.fn(),
    requireOpenPath: (path: string, owner?: unknown) => mocks.requireOpenPath(path, owner),
}));
vi.mock('@electron/features/documents/main/documentDialogCommon', async (importOriginal) => ({
    ...(await importOriginal<typeof DocumentDialogCommon>()),
    showOpenDocumentDialogForContext: vi.fn(async () => ({
        canceled: false,
        filePaths: ['/Users/reader/Documents/damaged.pdf'],
    })),
}));
vi.mock('@electron/recentFiles', () => ({ getRecentFiles: vi.fn(async () => []) }));
vi.mock('@electron/te', () => ({ te: (key: string) => key }));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
        debug: vi.fn(),
    }),
}));

function senderContext(id: number) {
    return {
        sender: {
            id,
            isDestroyed: () => false,
            send: vi.fn(),
        },
    };
}

type TSenderContext = ReturnType<typeof senderContext>;

function handlerContext(context: TSenderContext) {
    return context as never;
}

describe('direct batch open cancellation', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        vi.resetModules();
    });

    it('refuses to cancel a request another sender owns', async () => {
        const handlers = await import('@electron/features/documents/main/documentOpenHandlers');
        const owningContext = senderContext(7);
        const otherContext = senderContext(9);
        const started = Promise.withResolvers<AbortSignal>();
        mocks.openInputPaths.mockImplementationOnce(async (_paths, options) => {
            started.resolve(options!.signal!);
            return new Promise(() => undefined);
        });

        void handlers.handleOpenPdfDirectBatch(handlerContext(owningContext), ['/tmp/generated.pdf'], 'shared-id');
        const signal = await started.promise;

        expect(handlers.handleCancelOpenDocumentDirectBatch(handlerContext(otherContext), 'shared-id')).toBe(false);
        expect(signal.aborted).toBe(false);
        expect(handlers.handleCancelOpenDocumentDirectBatch(handlerContext(owningContext), 'shared-id')).toBe(true);
        expect(signal.aborted).toBe(true);
    });

    it('preserves encrypted PDF size failures across direct and batch IPC opens', async () => {
        const { PdfDecryptTooLargeError } = await import('@electron/file-access/workingCopyDecryption');
        const handlers = await import('@electron/features/documents/main/documentOpenHandlers');
        const context = handlerContext(senderContext(7));
        const openAttempts = [
            () => handlers.handleOpenPdfDirect(context, '/tmp/large-encrypted.pdf'),
            () => handlers.handleOpenPdfDirectBatch(context, ['/tmp/large-encrypted.pdf']),
        ];

        for (const open of openAttempts) {
            mocks.openInputPaths.mockRejectedValueOnce(
                new PdfDecryptTooLargeError(new Error('Encrypted PDF input exceeds the admission ceiling')),
            );
            const error = await open().then(
                () => null,
                (caught) => caught,
            );

            expect(findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA)).toEqual({
                code: 'too-large',
                message: 'Encrypted PDF input exceeds the admission ceiling',
            });
        }
    });

    it('preserves attributed combine input failure through IPC message-only transport', async () => {
        const handlers = await import('@electron/features/documents/main/documentOpenHandlers');
        const message = 'EVB_COMBINE_INPUT\n' + JSON.stringify({ input: 1, name: 'broken.tif', page: 7, detail: 'bad strip' });
        mocks.openInputPaths.mockRejectedValueOnce(Object.assign(new Error(message), { code: 'native-failure' }));
        const error = await handlers
            .handleOpenPdfDirectBatch(handlerContext(senderContext(7)), ['/tmp/first.pdf', '/tmp/broken.tif'], undefined, {
                forceCombine: true,
            })
            .then(
                () => null,
                (caught: unknown) => caught,
            );
        expect(error).toBeInstanceOf(Error);
        expect(findSerializableErrorEnvelope(new Error((error as Error).message), NATIVE_ERROR_ENVELOPE_SCHEMA)).toEqual({
            code: 'native-failure',
            message,
        });
    });

    it('sends a picked file the main process refused as its code and name, without tool output', async () => {
        const { DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA, DocumentOpenRefusalError } = await import('@contracts/documentOpenErrors');
        const handlers = await import('@electron/features/documents/main/documentOpenHandlers');
        mocks.openInputPaths.mockRejectedValueOnce(
            new DocumentOpenRefusalError(
                'invalid-pdf',
                'PDF rewrite failed: qpdf(rewrite) failed with exit code 2. WARNING: ' +
                    '/private/tmp/evb-viewer-u501/pdf-work-1/document.pdf: file is damaged',
                { fileName: 'damaged.pdf' },
            ),
        );

        const error = await handlers.handleOpenPdfDialog(handlerContext(senderContext(7))).then(
            () => null,
            (caught: unknown) => caught,
        );

        expect(findSerializableErrorEnvelope(error, DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA)).toEqual({
            code: 'invalid-pdf',
            message: 'invalid-pdf',
            fileName: 'damaged.pdf',
        });
        expect(error instanceof Error ? error.message : String(error)).not.toMatch(/qpdf|pdf-work|document\.pdf/u);
    });

    it('validates matchImagePageWidths at the IPC schema boundary and forwards it to openInputPaths', async () => {
        expect(
            v.safeParse(openDocumentDirectBatchArgs, [['/tmp/a.png'], 'req-1', { forceCombine: true, matchImagePageWidths: true }]).success,
        ).toBe(true);
        expect(
            v.safeParse(openDocumentDirectBatchArgs, [['/tmp/a.png'], 'req-1', { forceCombine: true, matchImagePageWidths: 'yes' }])
                .success,
        ).toBe(false);
        expect(
            v.safeParse(openDocumentDirectBatchArgs, [['/tmp/a.png'], 'req-1', { forceCombine: true, matchImagePageWidths: 1 }]).success,
        ).toBe(false);

        const handlers = await import('@electron/features/documents/main/documentOpenHandlers');
        const rawContext = senderContext(7);
        const context = handlerContext(rawContext);
        await handlers.handleOpenPdfDirectBatch(context, ['/tmp/a.png'], 'req-1', { forceCombine: true, matchImagePageWidths: true });
        expect(mocks.openInputPaths).toHaveBeenLastCalledWith(
            ['/tmp/a.png'],
            expect.objectContaining({ forceCombine: true, matchImagePageWidths: true }),
            rawContext.sender,
        );

        await handlers.handleOpenPdfDirectBatch(context, ['/tmp/a.png'], 'req-2', { forceCombine: true });
        expect(mocks.openInputPaths.mock.calls.at(-1)?.[1]).not.toHaveProperty('matchImagePageWidths');
    });
});
