import { beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createSessionId } from '@contracts/shared';
import type * as PlatformDocuments from '@app/utils/platformDocuments';
import type * as LoadOcrText from '@app/utils/ocr/loadOcrText';
import { exportTextAsDocx } from '@app/utils/exportTextAsDocx';

const mocks = vi.hoisted(() => ({
    saveDocxAs: vi.fn(),
    beginDocxFileStream: vi.fn(),
    writeDocxFileStreamChunk: vi.fn(),
    commitDocxFileStream: vi.fn(),
    cancelDocxFileStream: vi.fn(),
    cleanupFile: vi.fn(async () => undefined),
    openExport: vi.fn(async () => true),
    showItemInFolder: vi.fn(async () => true),
    prepareDocumentTextCatalogTextPages: vi.fn(),
}));

vi.mock('@app/utils/platformDocuments', async (importOriginal) => ({
    ...(await importOriginal<typeof PlatformDocuments>()),
    getDocumentFilesCapability: () => ({
        saveDocxAs: mocks.saveDocxAs,
        beginDocxFileStream: mocks.beginDocxFileStream,
        writeDocxFileStreamChunk: mocks.writeDocxFileStreamChunk,
        commitDocxFileStream: mocks.commitDocxFileStream,
        cancelDocxFileStream: mocks.cancelDocxFileStream,
    }),
    getDocumentWorkingCopyCapability: () => ({
        cleanupFile: mocks.cleanupFile,
    }),
    getDocumentWindowCapability: () => ({
        setWindowTitle: async () => undefined,
        showItemInFolder: mocks.showItemInFolder,
        openExport: mocks.openExport,
    }),
}));

vi.mock('@app/utils/ocr/loadOcrText', async (importOriginal) => ({
    ...(await importOriginal<typeof LoadOcrText>()),
    prepareDocumentTextCatalogTextPages: mocks.prepareDocumentTextCatalogTextPages,
}));

const WORKING_COPY = requireDocumentRef('/tmp/working/document.pdf');
const REVISION = requireDocumentRevisionToken('rev-1');

async function* singleChunk() {
    yield Uint8Array.of(0x50, 0x4b, 0x03, 0x04);
}

describe('exportTextAsDocx reveal action', () => {
    const toastAdd = vi.fn();
    const setError = vi.fn();
    const t = ((key: string, params?: Record<string, unknown>) => (params ? `${key}:${JSON.stringify(params)}` : key)) as Parameters<
        typeof exportTextAsDocx
    >[0]['t'];

    beforeEach(() => {
        vi.clearAllMocks();
        mocks.beginDocxFileStream.mockResolvedValue({ sessionId: createSessionId('docx') });
        mocks.writeDocxFileStreamChunk.mockResolvedValue(true);
        mocks.commitDocxFileStream.mockResolvedValue(true);
        mocks.cancelDocxFileStream.mockResolvedValue(true);
        mocks.showItemInFolder.mockResolvedValue(true);
        mocks.prepareDocumentTextCatalogTextPages.mockResolvedValue(['Page one text']);
    });

    it('adds a Reveal in Folder action to the desktop DOCX saved toast and surfaces reveal failures', async () => {
        const outPath = requireDocumentRef('/Users/tester/Documents/Report.docx');
        mocks.saveDocxAs.mockResolvedValueOnce(outPath);

        const exported = await exportTextAsDocx({
            workingCopyPath: WORKING_COPY,
            documentRevisionToken: REVISION,
            pdfDocument: { numPages: 1 } as never,
            buildDocxChunks: () => singleChunk(),
            t,
            toast: { add: toastAdd } as never,
            setError,
            localizeError: (error) => String(error),
        });

        expect(exported).toBe(true);
        expect(toastAdd).toHaveBeenCalledOnce();
        const toastPayload = toastAdd.mock.calls[0]![0] as {
            color: string;
            title: string;
            description: string;
            duration?: number;
            actions?: Array<{ label: string; icon?: string; onClick: () => void }>;
        };
        expect(toastPayload).toMatchObject({
            color: 'success',
            title: 'notifications.docxSavedTitle',
            description: 'notifications.docxSavedDescription:{"name":"Report.docx"}',
            duration: 8_000,
        });
        expect(toastPayload.actions).toHaveLength(2);
        expect(mocks.openExport).not.toHaveBeenCalled();
        toastPayload.actions![0]!.onClick();
        expect(mocks.openExport).toHaveBeenCalledExactlyOnceWith(outPath);
        expect(toastPayload.actions![1]).toMatchObject({
            label: 'status.showInFolder',
            icon: 'i-ph-folder-open',
        });

        toastPayload.actions![1]!.onClick();
        await vi.waitFor(() => {
            expect(mocks.showItemInFolder).toHaveBeenCalledExactlyOnceWith(outPath);
        });

        // When reveal returns false, a failure toast is presented.
        mocks.showItemInFolder.mockResolvedValueOnce(false);
        toastPayload.actions![1]!.onClick();
        await vi.waitFor(() => {
            expect(toastAdd).toHaveBeenCalledTimes(2);
        });
        expect(toastAdd.mock.calls[1]![0]).toMatchObject({
            color: 'error',
            title: 'errors.workspace.revealInFolderFailed',
        });
    });

    it('warns about a partial export after the available text is saved', async () => {
        mocks.saveDocxAs.mockResolvedValueOnce(requireDocumentRef('/Users/tester/Documents/Report.docx'));
        mocks.prepareDocumentTextCatalogTextPages.mockImplementationOnce(async (_path, _token, _count, _signal, onUnavailable) => {
            onUnavailable(2);
            return ['First', 'Third'];
        });
        expect(
            await exportTextAsDocx({
                workingCopyPath: WORKING_COPY,
                documentRevisionToken: REVISION,
                pdfDocument: { numPages: 3 } as never,
                buildDocxChunks: () => singleChunk(),
                t,
                toast: { add: toastAdd } as never,
                setError,
                localizeError: String,
            }),
        ).toBe(true);
        expect(mocks.commitDocxFileStream).toHaveBeenCalledOnce();
        expect(toastAdd.mock.calls[0]![0]).toMatchObject({
            color: 'warning',
            title: 'notifications.docxSavedTitle',
            description: 'notifications.docxPartialDescription:{"name":"Report.docx","pages":"2"}',
        });
    });

    it('omits the Reveal in Folder action when exporting in browser mode', async () => {
        const outPath = requireDocumentRef('browser://documents/abc/Report.docx');
        mocks.saveDocxAs.mockResolvedValueOnce(outPath);

        const exported = await exportTextAsDocx({
            workingCopyPath: WORKING_COPY,
            documentRevisionToken: REVISION,
            pdfDocument: { numPages: 1 } as never,
            buildDocxChunks: () => singleChunk(),
            t,
            toast: { add: toastAdd } as never,
            setError,
            localizeError: (error) => String(error),
        });

        expect(exported).toBe(true);
        expect(toastAdd).toHaveBeenCalledExactlyOnceWith({
            color: 'success',
            title: 'notifications.docxSavedTitle',
            description: 'notifications.docxSavedDescription:{"name":"Report.docx"}',
        });
        expect(mocks.cleanupFile).toHaveBeenCalledExactlyOnceWith(outPath);
    });

    it('preserves trailing spaces in the saved path passed to showItemInFolder', async () => {
        const outPath = requireDocumentRef('/Users/tester/Documents/Report.docx ');
        mocks.saveDocxAs.mockResolvedValueOnce(outPath);

        const exported = await exportTextAsDocx({
            workingCopyPath: WORKING_COPY,
            documentRevisionToken: REVISION,
            pdfDocument: { numPages: 1 } as never,
            buildDocxChunks: () => singleChunk(),
            t,
            toast: { add: toastAdd } as never,
            setError,
            localizeError: (error) => String(error),
        });

        expect(exported).toBe(true);
        const toastPayload = toastAdd.mock.calls[0]![0] as {
            actions?: Array<{ onClick: () => void }>;
        };
        toastPayload.actions![1]!.onClick();
        await vi.waitFor(() => {
            expect(mocks.showItemInFolder).toHaveBeenCalledExactlyOnceWith(outPath);
        });
    });

    it('invokes onExportStarted only after the save picker returns a destination path', async () => {
        const onExportStarted = vi.fn();
        mocks.saveDocxAs.mockResolvedValueOnce(null);
        expect(
            await exportTextAsDocx({
                workingCopyPath: WORKING_COPY,
                documentRevisionToken: REVISION,
                pdfDocument: { numPages: 1 } as never,
                onExportStarted,
                buildDocxChunks: () => singleChunk(),
                t,
                toast: { add: toastAdd } as never,
                setError,
                localizeError: String,
            }),
        ).toBe(false);
        expect(onExportStarted).not.toHaveBeenCalled();

        mocks.saveDocxAs.mockResolvedValueOnce(requireDocumentRef('/Users/tester/Documents/Report.docx'));
        expect(
            await exportTextAsDocx({
                workingCopyPath: WORKING_COPY,
                documentRevisionToken: REVISION,
                pdfDocument: { numPages: 1 } as never,
                onExportStarted,
                buildDocxChunks: () => singleChunk(),
                t,
                toast: { add: toastAdd } as never,
                setError,
                localizeError: String,
            }),
        ).toBe(true);
        expect(onExportStarted).toHaveBeenCalledOnce();
    });

    it('routes unknown pageCount through prepareDocumentTextCatalogTextPages with textOptions intact', async () => {
        const reviewPage = vi.fn((page) => page);
        mocks.saveDocxAs.mockResolvedValueOnce(requireDocumentRef('/Users/tester/Documents/Report.docx'));
        const exported = await exportTextAsDocx({
            workingCopyPath: WORKING_COPY,
            documentRevisionToken: REVISION,
            pdfDocument: null,
            textOptions: { reviewPage },
            buildDocxChunks: () => singleChunk(),
            t,
            toast: { add: toastAdd } as never,
            setError,
            localizeError: String,
        });
        expect(exported).toBe(true);
        expect(mocks.prepareDocumentTextCatalogTextPages).toHaveBeenCalledWith(
            WORKING_COPY,
            REVISION,
            undefined,
            undefined,
            expect.any(Function),
            expect.objectContaining({ reviewPage }),
        );
    });
});
