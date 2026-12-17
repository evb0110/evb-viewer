import { ref, shallowRef } from 'vue';
import { describe, expect, it } from 'vitest';
import { requireDocumentInstanceId } from '@contracts/documentInstanceId';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireTabId } from '@contracts/windowTabs';
import { useAssistantChatScope } from '@app/modules/workspace-shell/composables/useAssistantChatScope';
import type {
    describeTabDocument,
    IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

function createSessionFixture(documentInstanceId: string, documentSessionKey: string | null = null) {
    return {
        snapshot: ref({
            phase: 'open',
            identity: {
                documentSessionKey,
                documentInstanceId: requireDocumentInstanceId(documentInstanceId),
                revisionInfo: null,
            },
        }),
        createCommandTarget: (tabId: string) => ({
            kind: 'revision' as const,
            tabId: requireTabId(tabId),
            sessionId: 'session-1',
            sessionRevision: 1,
            documentRef: requireDocumentRef('/books/mueller.pdf'),
            documentInstanceId: requireDocumentInstanceId(documentInstanceId),
        }),
    } as unknown as IWorkspaceDocumentController;
}

function createTabDocumentFixture(fileName: string, originalPath: string) {
    return {
        fileName,
        originalPath: requireDocumentRef(originalPath),
    } as ReturnType<typeof describeTabDocument>;
}

describe('useAssistantChatScope', () => {
    it('keys conversations by tab and document instance, preserving Save As while isolating reopens and duplicate tabs', () => {
        const activeTabId = ref<string | null>('tab-1');
        const activeDocumentSession = shallowRef<IWorkspaceDocumentController | null>(createSessionFixture('inst-1'));
        const activeTabDocument = shallowRef<ReturnType<typeof describeTabDocument> | null>(
            createTabDocumentFixture('mueller.pdf', '/books/mueller.pdf'),
        );

        const { chatScope } = useAssistantChatScope({
            activeTabId,
            activeDocumentSession,
            activeTabDocument,
            isTabEmpty: () => false,
        });

        expect(chatScope.value?.key).toBe('tab:tab-1:inst-1');
        expect(chatScope.value?.title).toBe('mueller.pdf');

        // Save As keeps the same tab and documentInstanceId while changing the file path/title.
        activeTabDocument.value = createTabDocumentFixture('mueller-cleaned.pdf', '/books/mueller-cleaned.pdf');
        expect(chatScope.value?.key).toBe('tab:tab-1:inst-1');
        expect(chatScope.value?.title).toBe('mueller-cleaned.pdf');

        // Reopening the same file mints a new documentInstanceId and therefore a fresh scope key.
        activeDocumentSession.value = createSessionFixture('inst-2');
        expect(chatScope.value?.key).toBe('tab:tab-1:inst-2');

        // Opening the same file in another tab gets its own tab-scoped key.
        activeTabId.value = 'tab-2';
        activeDocumentSession.value = createSessionFixture('inst-3');
        expect(chatScope.value?.key).toBe('tab:tab-2:inst-3');
    });
});
