import {mkdir, mkdtemp, readFile, rm, symlink, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import {createPaneId} from '@contracts/editorPanes';
import {createEpochMs} from '@contracts/timestamps';
import {createTabId} from '@contracts/windowTabs';
import type {IDocumentsDialogContext} from '@electron/features/documents/documentsContexts';
import {
    commitDocumentMutation,
    documentRevisionToken,
    openDocumentFromFile,
    requireOpenDocument,
    setDocumentStoreRootForTests,
} from '@electron/file-access/documentStore';
import {allowOpenPath, requireOpenPath} from '@electron/file-access/openPathCapabilities';
import {getProtectedSignedOriginal, protectSignedOriginal} from '@electron/features/documents/main/signedOriginalProtection';
import {savePdfAs} from '@electron/features/documents/main/documentSave.service';
import {claimWorkspaceCheckpoint, clearWorkspaceCheckpoint, saveWorkspaceCheckpoint} from '@electron/workspaceCheckpointStore';

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        getPath: () => process.cwd(),
    },
    webContents: {
        fromId: () => undefined,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/recentFiles', () => ({
    addRecentFile: vi.fn(async () => undefined),
}));

vi.mock('@electron/menu', () => ({
    updateRecentFilesMenu: vi.fn(),
}));

vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    validatePdfFile: vi.fn(async () => ({isValid: true, tool: 'qpdf', errors: [], warnings: []})),
}));

vi.mock('@electron/features/documents/public/pdfSaveAsOptimization', () => ({
    optimizePdfForSaveAs: vi.fn(async () => null),
}));

async function createMinimalPdfBytes(): Promise<Uint8Array> {
    const pdf = await PDFDocument.create();
    pdf.addPage([200, 200]);
    return pdf.save();
}

describe('desktop signed-original protection across restart recovery', () => {
    let tempRoot = '';
    let storeDir = '';

    beforeEach(async () => {
        await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
        tempRoot = await mkdtemp(join(process.cwd(), '.devkit', 'signed-recovery-'));
        storeDir = join(tempRoot, 'store');
        await setDocumentStoreRootForTests(storeDir);
        await clearWorkspaceCheckpoint();
    });

    afterEach(async () => {
        await clearWorkspaceCheckpoint().catch(() => undefined);
        await setDocumentStoreRootForTests(null);
        if (tempRoot) {
            await rm(tempRoot, {recursive: true, force: true});
            tempRoot = '';
        }
    });

    it('preserves requiresSaveAsOnFirstSave and rejects Save As overwrite after restart when missing from last workspace layout', async () => {
        const originalPath = join(tempRoot, 'signed-original.pdf');
        const originalSymlink = join(tempRoot, 'signed-original-link.pdf');
        const safeCopyPath = join(tempRoot, 'signed-safe-copy.pdf');
        const originalBytes = await createMinimalPdfBytes();
        const editedBytes = await createMinimalPdfBytes();
        await writeFile(originalPath, originalBytes);
        await symlink(originalPath, originalSymlink);

        allowOpenPath(originalPath, 101);
        const entry = await openDocumentFromFile(requireOpenPath(originalPath, 101), {ownerWebContentsId: 101});
        // Simulate open-time rewrite/protection + user edit without writing a layout checkpoint for this tab.
        await protectSignedOriginal(entry, originalPath, entry.admission);
        await commitDocumentMutation(
            entry,
            null,
            {kind: 'rewrite', source: (file) => file.writeAt(0, editedBytes)},
            'replace-working-copy',
        );
        expect(getProtectedSignedOriginal(entry)).not.toBeNull();

        // Simulate full app restart: clears all in-memory openDocuments and WeakMap state while keeping storeDir on disk.
        await setDocumentStoreRootForTests(storeDir);

        const claimed = await claimWorkspaceCheckpoint(202);
        expect(claimed).not.toBeNull();
        expect(claimed!.tabs).toHaveLength(1);
        const recoveredTab = claimed!.tabs[0]!;
        expect(recoveredTab.sourceRef).toBe(requireDocumentRef(originalPath));
        expect(recoveredTab.requiresSaveAsOnFirstSave).toBe(true);
        expect(recoveredTab.workingCopyRef).not.toBeNull();

        const recoveredEntry = requireOpenDocument(recoveredTab.workingCopyRef!, 202);
        expect(getProtectedSignedOriginal(recoveredEntry)).not.toBeNull();

        const dialogContext: IDocumentsDialogContext = {
            sender: {id: 202} as IDocumentsDialogContext['sender'],
            senderId: 202,
            parentWindow: null,
        };
        const token = documentRevisionToken(recoveredEntry);

        // Save As targeting the original signed path or symlink must be rejected even without forbidOverwriteOriginal.
        await expect(
            savePdfAs(dialogContext, recoveredTab.workingCopyRef!, undefined, async () => originalPath, {
                expectedDocumentRevisionToken: token,
            }),
        ).rejects.toThrow('Cannot overwrite the signed original PDF');
        await expect(
            savePdfAs(dialogContext, recoveredTab.workingCopyRef!, undefined, async () => originalSymlink, {
                expectedDocumentRevisionToken: token,
            }),
        ).rejects.toThrow('Cannot overwrite the signed original PDF');
        expect(new Uint8Array(await readFile(originalPath))).toEqual(originalBytes);

        // Saving to a different path succeeds and clears the signed-original guard.
        const savedRef = await savePdfAs(dialogContext, recoveredTab.workingCopyRef!, undefined, async () => safeCopyPath, {
            expectedDocumentRevisionToken: token,
        });
        expect(savedRef).toBe(requireDocumentRef(safeCopyPath));
        expect(getProtectedSignedOriginal(recoveredEntry)).toBeNull();
    });

    it('re-arms the signed-original overwrite guard when recovering a tab present in the last workspace layout', async () => {
        const originalPath = join(tempRoot, 'layout-signed.pdf');
        const originalBytes = await createMinimalPdfBytes();
        const editedBytes = await createMinimalPdfBytes();
        await writeFile(originalPath, originalBytes);

        allowOpenPath(originalPath, 301);
        const entry = await openDocumentFromFile(requireOpenPath(originalPath, 301), {ownerWebContentsId: 301});
        await protectSignedOriginal(entry, originalPath, entry.admission);
        await commitDocumentMutation(
            entry,
            null,
            {kind: 'rewrite', source: (file) => file.writeAt(0, editedBytes)},
            'replace-working-copy',
        );

        const paneId = createPaneId();
        const tabId = createTabId();
        await saveWorkspaceCheckpoint(
            {
                version: 1,
                capturedAt: createEpochMs(1_700_000_000_000),
                activePaneId: paneId,
                activeTabId: tabId,
                layout: {type: 'leaf', paneId},
                panes: [{paneId, tabIds: [tabId], activeTabId: tabId}],
                tabs: [
                    {
                        tabId,
                        paneId,
                        fileName: 'layout-signed.pdf',
                        sourceRef: requireDocumentRef(originalPath),
                        workingCopyRef: requireDocumentRef(entry.ref),
                        requiresSaveAsOnFirstSave: true,
                        isDirty: true,
                        isDjvu: false,
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: 'custom',
                    },
                ],
            },
            301,
        );

        await setDocumentStoreRootForTests(storeDir);

        const claimed = await claimWorkspaceCheckpoint(401);
        expect(claimed).not.toBeNull();
        const recoveredTab = claimed!.tabs[0]!;
        expect(recoveredTab.requiresSaveAsOnFirstSave).toBe(true);

        const recoveredEntry = requireOpenDocument(recoveredTab.workingCopyRef!, 401);
        expect(getProtectedSignedOriginal(recoveredEntry)).not.toBeNull();

        const dialogContext: IDocumentsDialogContext = {
            sender: {id: 401} as IDocumentsDialogContext['sender'],
            senderId: 401,
            parentWindow: null,
        };
        await expect(
            savePdfAs(dialogContext, recoveredTab.workingCopyRef!, undefined, async () => originalPath, {
                expectedDocumentRevisionToken: documentRevisionToken(recoveredEntry),
            }),
        ).rejects.toThrow('Cannot overwrite the signed original PDF');
        expect(new Uint8Array(await readFile(originalPath))).toEqual(originalBytes);
    });
});
