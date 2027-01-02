import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
    createDocumentConformance,
    type IPdfConformanceIdleScheduler,
} from '@app/modules/workspace-shell/composables/document-session/createDocumentConformance';
import { createDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type IDocumentRevisionInfo } from '@contracts/documentRevision';
import type { TProtectedOriginalReason } from '@contracts/documentsPlatformFeatureSchemas';
import { requireEpochMs } from '@contracts/timestamps';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createPdfSourceJob } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';

const { mockReadPdfConformanceProfile, mockGetOriginalProtection } = vi.hoisted(() => ({
    mockReadPdfConformanceProfile: vi.fn(),
    mockGetOriginalProtection: vi.fn(),
}));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentPdfCapability: () => ({
        analyzePdfConformance: mockReadPdfConformanceProfile,
        getOriginalProtection: mockGetOriginalProtection,
    }),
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
        mockGetOriginalProtection.mockReset();
        mockGetOriginalProtection.mockResolvedValue(null);
    });

    it.each<[string, TProtectedOriginalReason | null | 'error', boolean]>([
        ['signed', 'signed-original', true],
        ['incomplete', 'incomplete-original', true],
        ['unprotected', null, false],
        ['inconclusive', 'error', true],
    ])('requires Save As for %s protection = %s', async (_label, outcome, forceSaveAs) => {
        const { conformance, path } = createHarness();
        if (outcome === 'error') {
            mockGetOriginalProtection.mockRejectedValue(new Error('analysis inconclusive'));
        } else {
            mockGetOriginalProtection.mockResolvedValue(outcome);
        }

        await expect(conformance.shouldForceSaveAsForWorkingCopy(path)).resolves.toBe(forceSaveAs);
    });

    it('refuses a stale same-path result and separately checks the new revision', async () => {
        const { conformance, path, state } = createHarness();
        const oldRead = deferred<TProtectedOriginalReason | null>();
        const currentRead = deferred<TProtectedOriginalReason | null>();
        mockGetOriginalProtection.mockReturnValueOnce(oldRead.promise).mockReturnValueOnce(currentRead.promise);
        state.documentRevisionInfo.value = revisionOf(path, 'drt1:7:1:old');
        const oldSave = conformance.shouldForceSaveAsForWorkingCopy(path);
        const oldRefused = expect(oldSave).rejects.toMatchObject({ code: 'STALE_REVISION' });
        state.documentRevisionInfo.value = revisionOf(path, 'drt1:7:2:new');
        const currentSave = conformance.shouldForceSaveAsForWorkingCopy(path);
        oldRead.resolve(null);
        await oldRefused;
        currentRead.resolve('signed-original');
        await expect(currentSave).resolves.toBe(true);
    });

    it('saves a copy when original protection cannot be read, even with an older unsigned profile', async () => {
        const { conformance, path, state } = createHarness();
        state.pdfConformanceProfile.value = unsignedProfile;
        mockGetOriginalProtection.mockRejectedValue(new Error('current bytes could not be read'));
        await expect(conformance.shouldForceSaveAsForWorkingCopy(path)).resolves.toBe(true);
    });
});
