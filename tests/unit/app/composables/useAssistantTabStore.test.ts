import { describe, expect, it } from 'vitest';
import { nextTick, watch } from 'vue';
import { assistantSessionKey } from '@contracts/assistant';
import { requireIsoTimestamp } from '@contracts/timestamps';
import { requireTabId } from '@contracts/windowTabs';
import { createAssistantTabStore } from '@app/composables/useAssistantTabStore';

describe('useAssistantTabStore', () => {
    it('returns the reactive proxy from ensureEntry so mutations trigger reactivity', () => {
        const store = createAssistantTabStore();
        const tabId = requireTabId('tab-1');
        const entry = store.ensureEntry(tabId);

        expect(entry).toBe(store.entriesByTabId[tabId]);
        expect(store.assistantBusyTabIds.value.has(tabId)).toBe(false);

        entry.sending = true;
        expect(store.assistantBusyTabIds.value.has(tabId)).toBe(true);
    });

    it('mutates newly created chat records through Vue proxies inside applyEvent', async () => {
        const store = createAssistantTabStore();
        const tabId = requireTabId('tab-2');
        const entry = store.syncEntryDocument(tabId, {
            kind: 'document',
            key: 'doc-1',
            title: 'Sample',
        });
        const sessionKey = assistantSessionKey('codex', 'doc-1');

        const observedText: string[] = [];
        watch(
            () => entry.chatsByInstanceId.codex?.items[0]?.text ?? '',
            (text) => {
                observedText.push(text);
            },
        );

        store.applyEvent({
            type: 'turn',
            tabId,
            sessionKey,
            turn: {
                id: 'turn-1',
                phase: 'thinking',
                startedAtMs: 1,
                usage: null,
            },
        });
        expect(store.assistantBusyTabIds.value.has(tabId)).toBe(true);

        store.applyEvent({
            type: 'item',
            tabId,
            sessionKey,
            item: {
                id: 'item-1',
                kind: 'assistant',
                text: 'Hello',
                turnId: 'turn-1',
                status: 'completed',
                createdAt: requireIsoTimestamp('2026-11-12T00:00:00.000Z'),
            },
        });
        await nextTick();
        expect(observedText).toContain('Hello');

        store.applyEvent({
            type: 'item-delta',
            tabId,
            sessionKey,
            itemId: 'item-1',
            delta: ' world',
        });
        await nextTick();
        expect(observedText).toContain('Hello world');
    });
});
