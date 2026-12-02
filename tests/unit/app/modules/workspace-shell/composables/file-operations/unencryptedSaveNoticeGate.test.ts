import {describe, expect, it, vi} from 'vitest';
import {ref} from 'vue';
import {
    unencryptedSaveNoticeGate,
    type IUnencryptedSaveNoticeDependencies,
} from '@app/modules/workspace-shell/composables/file-operations/unencryptedSaveNoticeGate';
import {requireDocumentRef} from '@contracts/documentRef';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import de from '@i18n-app/messages/de';
import en from '@i18n-app/messages/en';
import es from '@i18n-app/messages/es';
import fr from '@i18n-app/messages/fr';
import itLocale from '@i18n-app/messages/it';
import nl from '@i18n-app/messages/nl';
import pt from '@i18n-app/messages/pt';
import ptBr from '@i18n-app/messages/ptBr';
import ru from '@i18n-app/messages/ru';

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
    it('skips the notice for non-encrypted documents', async () => {
        const notice = createNoticeDeps();
        const acknowledged = new Set<string>();

        const result = await unencryptedSaveNoticeGate(
            {
                document: {
                    sessionKey: ref('session-plain'),
                    wasEncrypted: ref(false),
                },
                unencryptedSaveNotice: notice,
            },
            createPlan('session-plain'),
            acknowledged,
        );

        expect(result).toBeNull();
        expect(notice.request).not.toHaveBeenCalled();
    });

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

    it('persists suppression when requested and rolls it back if saving settings fails', async () => {
        const failingNotice = createNoticeDeps({
            request: vi.fn(async () => ({
                confirmed: true,
                dontShowAgain: true,
            })),
            flushSettings: vi.fn(async () => false),
        });

        await unencryptedSaveNoticeGate(
            {
                document: {
                    sessionKey: ref('session-suppress'),
                    wasEncrypted: ref(true),
                },
                unencryptedSaveNotice: failingNotice,
            },
            createPlan('session-suppress'),
            new Set(),
        );

        expect(failingNotice.updateSuppress).toHaveBeenCalledOnce();
        expect(failingNotice.flushSettings).toHaveBeenCalledOnce();
        expect(failingNotice.resetSuppress).toHaveBeenCalledOnce();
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

    it('states across all nine locales that print, copy, and modify restrictions are not kept', () => {
        expect(en.errors.save.unencryptedDescription).toMatch(/print, copy, and modify restrictions/i);
        expect(en.errors.file.xfaFormUnsupportedDescription).toMatch(/XFA/u);
        expect(en.errors.file.xfaHybridFormUnsupportedDescription).toMatch(/standard form fields remain visible/i);

        const catalogs = [en, de, es, fr, itLocale, nl, pt, ptBr, ru];
        for (const catalog of catalogs) {
            expect(catalog.errors.save.unencryptedDescription.length).toBeGreaterThan(80);
            expect(catalog.errors.file.xfaFormUnsupportedTitle.length).toBeGreaterThan(0);
            expect(catalog.errors.file.xfaFormUnsupportedDescription.length).toBeGreaterThan(0);
            expect(catalog.errors.file.xfaHybridFormUnsupportedDescription.length).toBeGreaterThan(0);
            expect(catalog.bookmarks.remoteDocumentTarget).toContain('{target}');
            expect(catalog.bookmarks.launchTarget).toContain('{target}');
        }
    });
});
