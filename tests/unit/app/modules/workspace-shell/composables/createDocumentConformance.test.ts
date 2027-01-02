import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
    createDocumentConformance,
    type IPdfConformanceIdleScheduler,
} from '@app/modules/workspace-shell/composables/document-session/createDocumentConformance';
import { createDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type IDocumentRevisionInfo } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import type { TPdfSaveMode } from '@contracts/pdfConformance';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createPdfSourceJob } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';

const { mockReadPdfConformanceProfile } = vi.hoisted(() => ({ mockReadPdfConformanceProfile: vi.fn() }));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentPdfCapability: () => ({ analyzePdfConformance: mockReadPdfConformanceProfile }),
}));

const unsignedProfile = {
    isSigned: false,
    isEncrypted: false,
    isTagged: false,
    pdfaLevel: null,
    hasAcroForm: false,
    hasXfa: false,
    canIncrementalSave: true,
    saveRestrictions: [] as string[],
};

const signedProfile = {
    ...unsignedProfile,
    isSigned: true,
    canIncrementalSave: false,
    saveRestrictions: ['signed'],
};

function deferred<T>() {
    let resolve: ((value: T) => void) | null = null;
    let reject: ((reason: unknown) => void) | null = null;
    const promise = new Promise<T>((resolvePromise, rejectPromise) => {
        resolve = resolvePromise;
        reject = rejectPromise;
    });
    return {
        promise,
        reject: (reason: unknown) => reject?.(reason),
        resolve: (value: T) => resolve?.(value),
    };
}

function createIdleScheduler(): IPdfConformanceIdleScheduler {
    let nextHandle = 0;
    const callbacks = new Map<number, () => void>();
    return {
        cancel: (handle) => callbacks.delete(handle),
        schedule(callback) {
            const handle = ++nextHandle;
            callbacks.set(handle, callback);
            return handle;
        },
    };
}

function revisionOf(documentRef: TDocumentRef, token: string): IDocumentRevisionInfo {
    return {
        version: 1,
        token: requireDocumentRevisionToken(token),
        documentRef,
        authority: 'electron-working-copy',
        contentRevision: 1,
        mintedAt: requireEpochMs(1),
    };
}

function createHarness(path = '/tmp/book.pdf') {
    const documentRef = requireDocumentRef(path);
    const state = createDocumentSessionState({
        document: createWorkspaceDocumentController({ tabId: 'tab-1' }),
        admitPdfSource: (intent) => createPdfSourceJob(intent, {}),
    });
    state.workingCopyPath.value = documentRef;
    const conformance = createDocumentConformance(state, createIdleScheduler());
    return {
        conformance,
        path: documentRef,
        state,
    };
}

describe('createDocumentConformance', () => {
    beforeEach(() => {
        mockReadPdfConformanceProfile.mockReset();
        mockReadPdfConformanceProfile.mockResolvedValue(unsignedProfile);
    });

    it.each<[string, TPdfSaveMode, boolean, typeof unsignedProfile | null]>([
        [
            'clean signed (notes stay incremental)',
            'incremental',
            false,
            { ...unsignedProfile, isSigned: true, canIncrementalSave: true, saveRestrictions: ['signed_original_requires_save_as'] },
        ],
        ['signed rewrite', 'rewrite', true, signedProfile],
        ['protected signed after rewrite even on incremental note', 'incremental', true, signedProfile],
        ['inconclusive', 'incremental', true, null],
    ])('requires Save As for %s analysis in %s mode = %s', async (_analysis, mode, forceSaveAs, profile) => {
        const { conformance, path } = createHarness();
        if (profile) {
            mockReadPdfConformanceProfile.mockResolvedValue(profile);
        } else {
            mockReadPdfConformanceProfile.mockRejectedValue(new Error('analysis inconclusive'));
        }

        await expect(conformance.shouldForceSaveAsForWorkingCopy(mode, path)).resolves.toBe(forceSaveAs);
    });

    it('refuses a stale same-path result and separately checks the new revision', async () => {
        const { conformance, path, state } = createHarness();
        const oldRead = deferred<typeof unsignedProfile>();
        const currentRead = deferred<typeof unsignedProfile>();
        mockReadPdfConformanceProfile.mockReturnValueOnce(oldRead.promise).mockReturnValueOnce(currentRead.promise);
        state.documentRevisionInfo.value = revisionOf(path, 'drt1:7:1:old');
        const oldSave = conformance.shouldForceSaveAsForWorkingCopy('rewrite', path);
        const oldRefused = expect(oldSave).rejects.toMatchObject({ code: 'STALE_REVISION' });
        state.documentRevisionInfo.value = revisionOf(path, 'drt1:7:2:new');
        const currentSave = conformance.shouldForceSaveAsForWorkingCopy('rewrite', path);
        oldRead.resolve(unsignedProfile);
        await oldRefused;
        currentRead.resolve({
            ...unsignedProfile,
            isSigned: true,
            saveRestrictions: ['signed'],
        });
        await expect(currentSave).resolves.toBe(true);
    });

    it('saves a copy when the current save restrictions cannot be read, even with an older unsigned profile', async () => {
        const { conformance, path, state } = createHarness();
        state.pdfConformanceProfile.value = unsignedProfile;
        mockReadPdfConformanceProfile.mockRejectedValue(new Error('current bytes could not be read'));
        await expect(conformance.shouldForceSaveAsForWorkingCopy('rewrite', path)).resolves.toBe(true);
    });
});
