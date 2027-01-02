import { describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import {
    unencryptedSaveNoticeGate,
    type IUnencryptedSaveNoticeDependencies,
} from '@app/modules/workspace-shell/composables/file-operations/unencryptedSaveNoticeGate';
import { requireDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import {
    createDeps,
    useWorkspaceSaveServiceForTest,
} from '@tests/unit/app/modules/workspace-shell/composables/file-operations/workspaceSaveServiceFixture';

function createNoticeDeps(overrides: Partial<IUnencryptedSaveNoticeDependencies> = {}): IUnencryptedSaveNoticeDependencies {
    return {
        request: vi.fn(async () => ({
            confirmed: true,
            dontShowAgain: false,
        })),
        suppress: ref(false),
        updateSuppress: vi.fn(),
        resetSuppress: vi.fn(),
        flushSettings: vi.fn(async () => true),
        ...overrides,
    };
}

function createPlan(sessionKey: string | null) {
    return {
        target: {
            expectedDocumentSessionKey: sessionKey,
            expectedOriginalPath: requireDocumentRef('/tmp/restricted.pdf'),
            expectedWorkingPath: requireDocumentRef('/tmp/restricted-working.pdf'),
            expectedRevisionToken: 'rev-1' as TDocumentRevisionToken,
        },
    };
}

describe('unencryptedSaveNoticeGate', () => {
    it('shows the notice once per open session for an encrypted or restricted PDF and re-prompts on reopen', async () => {
        const notice = createNoticeDeps();
        const acknowledged = new Set<string>();
        const deps = {
            document: {
                sessionKey: ref('session-1'),
                wasEncrypted: ref(true),
            },
            unencryptedSaveNotice: notice,
        };

        expect(await unencryptedSaveNoticeGate(deps, createPlan('session-1'), acknowledged)).toBeNull();
        expect(notice.request).toHaveBeenCalledTimes(1);
        expect(acknowledged.has('session-1')).toBe(true);

        // Second save in the same session does not re-prompt.
        expect(await unencryptedSaveNoticeGate(deps, createPlan('session-1'), acknowledged)).toBeNull();
        expect(notice.request).toHaveBeenCalledTimes(1);

        // Reopening starts a new session key and prompts again.
        deps.document.sessionKey.value = 'session-2';
        expect(await unencryptedSaveNoticeGate(deps, createPlan('session-2'), acknowledged)).toBeNull();
        expect(notice.request).toHaveBeenCalledTimes(2);
    });

    it('aborts save without acknowledging when the user cancels', async () => {
        const notice = createNoticeDeps({
            request: vi.fn(async () => ({
                confirmed: false,
                dontShowAgain: false,
            })),
        });
        const acknowledged = new Set<string>();

        const result = await unencryptedSaveNoticeGate(
            {
                document: {
                    sessionKey: ref('session-cancel'),
                    wasEncrypted: ref(true),
                },
                unencryptedSaveNotice: notice,
            },
            createPlan('session-cancel'),
            acknowledged,
        );

        expect(result).toEqual(
            expect.objectContaining({
                status: 'not-saved',
                reason: 'cancelled',
            }),
        );
        expect(acknowledged.has('session-cancel')).toBe(false);
    });

    it('fails closed when the notice presenter is unavailable', async () => {
        const result = await unencryptedSaveNoticeGate(
            {
                document: {
                    sessionKey: ref('session-missing'),
                    wasEncrypted: ref(true),
                },
            },
            createPlan('session-missing'),
            new Set(),
        );

        expect(result).toEqual(
            expect.objectContaining({
                status: 'not-saved',
                reason: 'capability-unavailable',
            }),
        );
    });

    it('asks again on Save after confirming an extracted copy, leaves the original untouched on cancel, and lets an earlier Save count for Extract', async () => {
        const requestUnencryptedSaveNotice = vi
            .fn<IUnencryptedSaveNoticeDependencies['request']>()
            .mockResolvedValueOnce({ confirmed: true, dontShowAgain: false })
            .mockResolvedValueOnce({ confirmed: false, dontShowAgain: false })
            .mockResolvedValueOnce({ confirmed: true, dontShowAgain: false });
        const { deps } = createDeps({
            wasEncrypted: ref(true),
            requestUnencryptedSaveNotice,
            pageLabelsDirty: ref(true),
            pageLabelRanges: ref([
                {
                    startPage: 1,
                    style: 'D',
                    prefix: 'p-',
                    startNumber: 1,
                },
            ]),
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        // Confirming Extract uses a copy of the acknowledged set.
        expect(await service.confirmUnencryptedSave()).toBe(true);
        expect(requestUnencryptedSaveNotice).toHaveBeenCalledTimes(1);

        // A later Save still asks; canceling writes nothing and leaves the original protected.
        expect(await service.handleSave()).toBe(false);
        expect(requestUnencryptedSaveNotice).toHaveBeenCalledTimes(2);
        expect(deps.saveWorkingCopy).not.toHaveBeenCalled();
        expect(deps.trySavePdfNativeMutations).not.toHaveBeenCalled();

        // Once Save itself is confirmed, a later Extract does not ask again in the same session.
        expect(await service.handleSave()).toBe(true);
        expect(requestUnencryptedSaveNotice).toHaveBeenCalledTimes(3);
        expect(deps.trySavePdfNativeMutations).toHaveBeenCalledTimes(1);
        expect(await service.confirmUnencryptedSave()).toBe(true);
        expect(requestUnencryptedSaveNotice).toHaveBeenCalledTimes(3);
    });
});
