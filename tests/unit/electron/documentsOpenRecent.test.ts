import {beforeEach, describe, expect, it, vi} from 'vitest';
import {DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA} from '@contracts/documentOpenErrors';
import {findSerializableErrorEnvelope} from '@contracts/serializableError';

const mocks = vi.hoisted(() => {
    const allowedPathsByOwner = new Map<number, Set<string>>();
    const getOwnerId = (owner: number | {id?: number} | undefined) => (typeof owner === 'number' ? owner : (owner?.id ?? 0));
    return {
        allowedPathsByOwner,
        missingPaths: new Set<string>(),
        getOwnerId,
        getRecentFiles: vi.fn(),
        logRejectedOpenPath: vi.fn(),
        handlePdfOpeningGeometry: vi.fn(),
        openInputPaths: vi.fn(),
        showOpenDialog: vi.fn(),
        showOpenDocumentDialog: vi.fn(),
        logger: {
            debug: vi.fn(),
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        },
    };
});

vi.mock('electron', () => ({
    app: {getPath: vi.fn(() => '/home/test/Documents')},
    dialog: {showOpenDialog: (...args: unknown[]) => mocks.showOpenDialog(...args)},
}));
vi.mock('@electron/te', () => ({te: (key: string) => key}));
vi.mock('@electron/utils/createLogger', () => ({createLogger: () => mocks.logger}));
vi.mock('@electron/image/pdfConversion', () => ({isSupportedOpenPath: () => true}));
vi.mock('@electron/recentFiles', () => ({getRecentFiles: mocks.getRecentFiles}));
vi.mock('@electron/features/documents/main/openInputPaths.service', () => ({openInputPaths: mocks.openInputPaths}));
vi.mock('@electron/features/documents/main/nativePdfMetadata', () => ({handlePdfOpeningGeometry: mocks.handlePdfOpeningGeometry}));
vi.mock('@electron/features/documents/main/documentDialogCommon', () => ({
    errorWithDetails: (fallbackMessage: string, details: unknown) =>
        details instanceof Error ? new Error(`${fallbackMessage}: ${details.message}`) : new Error(fallbackMessage),
    showOpenDocumentDialogForContext: mocks.showOpenDocumentDialog,
}));
vi.mock('@electron/file-access/openPathCapabilities', () => ({
    allowOpenPath: (filePath: string, owner?: number | {id?: number}) => {
        if (mocks.missingPaths.has(filePath)) {
            return null;
        }
        const ownerId = mocks.getOwnerId(owner);
        const allowedPaths = mocks.allowedPathsByOwner.get(ownerId) ?? new Set<string>();
        allowedPaths.add(filePath);
        mocks.allowedPathsByOwner.set(ownerId, allowedPaths);
        return filePath;
    },
    logRejectedOpenPath: mocks.logRejectedOpenPath,
    requireOpenPath: (filePath: string, owner?: number | {id?: number}) => {
        const ownerId = mocks.getOwnerId(owner);
        if (!mocks.allowedPathsByOwner.get(ownerId)?.has(filePath)) {
            throw new Error(`Path not allowed: ${filePath}`);
        }
        return filePath;
    },
}));

function createOpenContext(ownerId: number) {
    const sender = {id: ownerId} as Electron.WebContents;
    return {
        sender,
        senderId: ownerId,
    };
}

describe('document direct-open recent authorization', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.allowedPathsByOwner.clear();
        mocks.missingPaths.clear();
        mocks.getRecentFiles.mockResolvedValue([]);
        mocks.handlePdfOpeningGeometry.mockResolvedValue(null);
        mocks.openInputPaths.mockResolvedValue(null);
        mocks.showOpenDialog.mockResolvedValue({
            canceled: true,
            filePaths: [],
        });
    });

    it('opens the exact trusted recent path after restart when another recent file shares its basename', async () => {
        const recentPath = '/tmp/duplicate-source-a/restart-recent.pdf';
        const siblingPath = '/tmp/duplicate-source-b/restart-recent.pdf';
        mocks.getRecentFiles.mockResolvedValue([
            {
                originalPath: siblingPath,
                fileName: 'restart-recent.pdf',
                timestamp: 2,
                fileSize: 64,
            },
            {
                originalPath: recentPath,
                fileName: 'restart-recent.pdf',
                timestamp: 1,
                fileSize: 64,
            },
        ]);
        mocks.openInputPaths.mockResolvedValue({
            kind: 'pdf',
            originalPath: recentPath,
            workingPath: '/tmp/restart-recent-working.pdf',
        });
        const {handleOpenPdfDirect} = await import('@electron/features/documents/main/documentOpenHandlers');
        const context = createOpenContext(42);

        await expect(handleOpenPdfDirect(context, recentPath)).resolves.toEqual({
            kind: 'pdf',
            originalPath: recentPath,
            workingPath: '/tmp/restart-recent-working.pdf',
        });

        expect(mocks.openInputPaths).toHaveBeenCalledWith([recentPath], {}, context.sender);
        expect(mocks.logRejectedOpenPath).not.toHaveBeenCalled();
    });

    it('opens paths granted to the requesting renderer without consulting recents', async () => {
        const grantedPath = '/tmp/direct-granted.pdf';
        const context = createOpenContext(42);
        mocks.allowedPathsByOwner.set(42, new Set([grantedPath]));
        mocks.openInputPaths.mockResolvedValue({
            kind: 'pdf',
            originalPath: grantedPath,
            workingPath: '/tmp/direct-granted-working.pdf',
        });
        const {handleOpenPdfDirect} = await import('@electron/features/documents/main/documentOpenHandlers');

        await expect(handleOpenPdfDirect(context, grantedPath)).resolves.toEqual({
            kind: 'pdf',
            originalPath: grantedPath,
            workingPath: '/tmp/direct-granted-working.pdf',
        });

        expect(mocks.getRecentFiles).not.toHaveBeenCalled();
        expect(mocks.openInputPaths).toHaveBeenCalledWith([grantedPath], {}, context.sender);
        expect(mocks.logRejectedOpenPath).not.toHaveBeenCalled();
    });

    it('returns the admitted working copy without waiting for or probing geometry', async () => {
        const directPath = '/tmp/cold-large.pdf';
        const context = createOpenContext(42);
        mocks.allowedPathsByOwner.set(42, new Set([directPath]));
        mocks.openInputPaths.mockResolvedValueOnce({
            kind: 'pdf',
            originalPath: directPath,
            workingPath: '/tmp/cold-large-working.pdf',
        });
        const {handleOpenPdfDirect} = await import('@electron/features/documents/main/documentOpenHandlers');

        await expect(handleOpenPdfDirect(context, directPath)).resolves.toEqual({
            kind: 'pdf',
            originalPath: directPath,
            workingPath: '/tmp/cold-large-working.pdf',
        });
        expect(mocks.handlePdfOpeningGeometry).not.toHaveBeenCalled();
        expect(mocks.openInputPaths).toHaveBeenCalledWith([directPath], {}, context.sender);
    });

    it("carries a restore open's Recent Files exemption and refuses a malformed request", async () => {
        const restoredPath = '/tmp/restored-tab.pdf';
        const context = createOpenContext(42);
        mocks.allowedPathsByOwner.set(42, new Set([restoredPath]));
        const {handleOpenPdfDirect} = await import('@electron/features/documents/main/documentOpenHandlers');

        await handleOpenPdfDirect(context, restoredPath, {recordRecent: false});
        mocks.openInputPaths.mockImplementationOnce(async (_paths, {passwordBytes}: {passwordBytes: Uint8Array}) => {
            expect(passwordBytes).toEqual(Uint8Array.of(115, 101, 99, 114, 101, 116));
        });
        await handleOpenPdfDirect(context, restoredPath, {password: 'secret', recordRecent: true});
        expect(mocks.openInputPaths.mock.calls).toEqual([
            [[restoredPath], {recordRecent: false}, context.sender],
            [[restoredPath], {passwordBytes: new Uint8Array(6)}, context.sender],
        ]);

        for (const malformed of ['secret', [], {recordRecent: 'no'}, {recordRecent: false, extra: 1}, null]) {
            await expect(handleOpenPdfDirect(context, restoredPath, malformed)).rejects.toThrow('errors.file.invalid');
        }
        expect(mocks.openInputPaths).toHaveBeenCalledTimes(2);
    });

    it('rejects paths granted only to a different owner', async () => {
        const wronglyGrantedPath = '/tmp/wrong-owner.pdf';
        mocks.allowedPathsByOwner.set(0, new Set([wronglyGrantedPath]));
        const {handleOpenPdfDirect} = await import('@electron/features/documents/main/documentOpenHandlers');

        await expect(handleOpenPdfDirect(createOpenContext(42), wronglyGrantedPath)).rejects.toThrow('errors.file.invalid');

        expect(mocks.openInputPaths).not.toHaveBeenCalled();
        expect(mocks.logRejectedOpenPath).toHaveBeenCalledWith(wronglyGrantedPath);
    });

    it('still rejects a direct-open path that is neither capability-granted nor recent', async () => {
        const unknownPath = '/tmp/not-recent.pdf';
        const {handleOpenPdfDirect} = await import('@electron/features/documents/main/documentOpenHandlers');

        await expect(handleOpenPdfDirect(createOpenContext(24), unknownPath)).rejects.toThrow('errors.file.invalid');

        expect(mocks.openInputPaths).not.toHaveBeenCalled();
        expect(mocks.logRejectedOpenPath).toHaveBeenCalledWith(unknownPath);
    });

    it('names a Recent file that is gone instead of refusing it', async () => {
        const gonePath = '/tmp/moved-away/gone.pdf';
        mocks.getRecentFiles.mockResolvedValue([
            {
                originalPath: gonePath,
                fileName: 'gone.pdf',
            },
        ]);
        mocks.missingPaths.add(gonePath);
        const {handleOpenPdfDirect} = await import('@electron/features/documents/main/documentOpenHandlers');

        const refusal = await handleOpenPdfDirect(createOpenContext(7), gonePath).catch((error: unknown) => error);

        expect(refusal).toBeInstanceOf(Error);
        expect(findSerializableErrorEnvelope(refusal, DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA)).toEqual({
            code: 'not-found',
            message: 'not-found',
            fileName: 'gone.pdf',
        });
        expect(mocks.openInputPaths).not.toHaveBeenCalled();
    });

    it('starts the image dialog in the Documents directory', async () => {
        const {handleOpenImageDialog} = await import('@electron/features/documents/main/documentOpenHandlers');
        const context = {
            ...createOpenContext(42),
            parentWindow: null,
        };

        await expect(handleOpenImageDialog(context)).resolves.toBeNull();

        expect(mocks.showOpenDialog).toHaveBeenCalledWith(
            expect.objectContaining({
                defaultPath: '/home/test/Documents',
                properties: ['openFile'],
            }),
        );
    });
});
