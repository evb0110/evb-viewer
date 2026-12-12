import type { InjectionKey, Ref } from 'vue';
import type { IAgentAssistantChatScope, IAgentAssistantImageAttachment } from '@contracts/agent';
import {
    assistantSessionKey,
    type IAssistantChat,
    type IAssistantEvent,
    type IAssistantInstanceStatus,
    type IAssistantSelection,
    type IAssistantState,
} from '@contracts/assistant';
import { parseTabId } from '@contracts/windowTabs';
import { getAgentCapability } from '@app/utils/getAgentCapability';
import { guardAsync } from '@app/utils/asyncGuard';

export interface IAssistantTimelineScrollState {
    follow: 'following' | 'released';
    scrollTop: number;
}

export interface IAssistantComposerImageEntry extends IAgentAssistantImageAttachment {
    previewDataUrl?: string;
}

export interface ITabAssistantStoreEntry {
    tabId: string;
    documentInstanceId: string | null;
    scopeKey: string | null;
    selection: IAssistantSelection | null;
    draft: string;
    composerImages: IAssistantComposerImageEntry[];
    composerError: string;
    chatsByInstanceId: Record<string, IAssistantChat>;
    sessionKeyByInstanceId: Record<string, string>;
    sending: boolean;
    interrupting: boolean;
    busyAction: string | null;
    scrollBySessionKey: Record<string, IAssistantTimelineScrollState>;
}

const TERMINAL_TURN_PHASES = new Set(['idle', 'done', 'failed', 'cancelled']);

function isChatTurnActive(chat: IAssistantChat | null | undefined) {
    return Boolean(chat?.turn && !TERMINAL_TURN_PHASES.has(chat.turn.phase));
}

function createEmptyTabEntry(tabId: string, defaultSelection: IAssistantSelection | null): ITabAssistantStoreEntry {
    return {
        tabId,
        documentInstanceId: null,
        scopeKey: null,
        selection: defaultSelection ? { ...defaultSelection } : null,
        draft: '',
        composerImages: [],
        composerError: '',
        chatsByInstanceId: {},
        sessionKeyByInstanceId: {},
        sending: false,
        interrupting: false,
        busyAction: null,
        scrollBySessionKey: {},
    };
}

export interface IAssistantTabStore {
    supported: Ref<boolean>;
    enabled: Ref<boolean>;
    instances: Ref<IAssistantInstanceStatus[]>;
    defaultSelection: Ref<IAssistantSelection | null>;
    entriesByTabId: Record<string, ITabAssistantStoreEntry>;
    assistantBusyTabIds: Readonly<Ref<ReadonlySet<string>>>;
    ensureEntry(tabId: string, defaultSelection?: IAssistantSelection | null): ITabAssistantStoreEntry;
    syncEntryDocument(tabId: string, scope: IAgentAssistantChatScope | null): ITabAssistantStoreEntry;
    applyStateSnapshot(tabId: string | null, instanceId: string | null, next: IAssistantState): void;
    applyEvent(event: IAssistantEvent): void;
    disposeTab(tabId: string): void;
    clearAll(): void;
}

const assistantTabStoreKey: InjectionKey<IAssistantTabStore> = Symbol('assistant-tab-store');

export function createAssistantTabStore(options: { initialSelection?: IAssistantSelection | null } = {}): IAssistantTabStore {
    const supported = ref(true);
    const enabled = ref(true);
    const instances = shallowRef<IAssistantInstanceStatus[]>([]);
    const defaultSelection = shallowRef<IAssistantSelection | null>(options.initialSelection ? { ...options.initialSelection } : null);
    const entriesByTabId = reactive<Record<string, ITabAssistantStoreEntry>>({});

    function ensureEntry(tabId: string, seedSelection?: IAssistantSelection | null): ITabAssistantStoreEntry {
        let entry = entriesByTabId[tabId];
        if (!entry) {
            const initial = seedSelection ?? defaultSelection.value;
            entriesByTabId[tabId] = createEmptyTabEntry(tabId, initial);
            entry = entriesByTabId[tabId]!;
        }
        return entry;
    }

    function syncEntryDocument(tabId: string, scope: IAgentAssistantChatScope | null): ITabAssistantStoreEntry {
        const entry = ensureEntry(tabId);
        if (scope?.tabId && scope.tabId !== tabId) {
            return entry;
        }
        const nextDocumentInstanceId = scope?.documentInstanceId ?? null;
        const nextScopeKey = scope?.key ?? null;
        const documentReplaced =
            (entry.documentInstanceId !== null && nextDocumentInstanceId !== null && entry.documentInstanceId !== nextDocumentInstanceId) ||
            (entry.documentInstanceId === null &&
                nextDocumentInstanceId === null &&
                entry.scopeKey !== null &&
                nextScopeKey !== null &&
                entry.scopeKey !== nextScopeKey);
        if (documentReplaced) {
            entry.draft = '';
            entry.composerImages = [];
            entry.composerError = '';
            entry.chatsByInstanceId = {};
            entry.sessionKeyByInstanceId = {};
            entry.sending = false;
            entry.interrupting = false;
            entry.busyAction = null;
            entry.scrollBySessionKey = {};
        }
        if (nextDocumentInstanceId !== null) {
            entry.documentInstanceId = nextDocumentInstanceId;
        }
        if (nextScopeKey !== null) {
            entry.scopeKey = nextScopeKey;
        }
        return entry;
    }

    function applyStateSnapshot(tabId: string | null, instanceId: string | null, next: IAssistantState) {
        supported.value = next.supported;
        enabled.value = next.enabled;
        instances.value = next.instances;
        if (next.selection) {
            defaultSelection.value = { ...next.selection };
        }
        if (!tabId) {
            return;
        }
        const entry = ensureEntry(tabId);
        if (next.chat) {
            if (next.chat.scope.tabId && next.chat.scope.tabId !== tabId) {
                return;
            }
            const chatInstanceId = next.chat.instanceId;
            entry.chatsByInstanceId[chatInstanceId] = next.chat;
            entry.sessionKeyByInstanceId[chatInstanceId] = next.chat.sessionKey;
        } else if (instanceId && entry.chatsByInstanceId[instanceId]) {
            Reflect.deleteProperty(entry.chatsByInstanceId, instanceId);
        }
    }

    function findTargetEntriesForEvent(
        tabId: string | null | undefined,
        sessionKey: string,
    ): Array<{ entry: ITabAssistantStoreEntry; instanceId: string | null }> {
        if (tabId) {
            const entry = ensureEntry(tabId);
            const matchedInstance =
                Object.entries(entry.sessionKeyByInstanceId).find(([, key]) => key === sessionKey)?.[0] ??
                Object.entries(entry.chatsByInstanceId).find(([, chat]) => chat.sessionKey === sessionKey)?.[0] ??
                (entry.selection && entry.scopeKey && assistantSessionKey(entry.selection.instanceId, entry.scopeKey) === sessionKey
                    ? entry.selection.instanceId
                    : null);
            return [{ entry, instanceId: matchedInstance }];
        }
        const matched: Array<{ entry: ITabAssistantStoreEntry; instanceId: string | null }> = [];
        for (const entry of Object.values(entriesByTabId)) {
            const byMap = Object.entries(entry.sessionKeyByInstanceId).find(([, key]) => key === sessionKey)?.[0];
            if (byMap) {
                matched.push({ entry, instanceId: byMap });
                continue;
            }
            const byChat = Object.entries(entry.chatsByInstanceId).find(([, chat]) => chat.sessionKey === sessionKey)?.[0];
            if (byChat) {
                matched.push({ entry, instanceId: byChat });
                continue;
            }
            if (entry.selection && entry.scopeKey && assistantSessionKey(entry.selection.instanceId, entry.scopeKey) === sessionKey) {
                matched.push({ entry, instanceId: entry.selection.instanceId });
            }
        }
        return matched;
    }

    function applyEvent(event: IAssistantEvent) {
        if (event.type === 'instances') {
            instances.value = event.instances;
            return;
        }
        if (event.type === 'chat') {
            const targetTabId = event.tabId ?? event.chat.scope.tabId ?? null;
            const targets = findTargetEntriesForEvent(targetTabId, event.chat.sessionKey);
            for (const { entry } of targets) {
                entry.chatsByInstanceId[event.chat.instanceId] = event.chat;
                entry.sessionKeyByInstanceId[event.chat.instanceId] = event.chat.sessionKey;
            }
            return;
        }
        const targets = findTargetEntriesForEvent(event.tabId, event.sessionKey);
        for (const { entry, instanceId } of targets) {
            const resolvedInstanceId = instanceId ?? event.sessionKey.split(':')[0] ?? null;
            if (!resolvedInstanceId) {
                continue;
            }
            let current = entry.chatsByInstanceId[resolvedInstanceId];
            if (!current) {
                const scopeKey = entry.scopeKey;
                if (!scopeKey) {
                    continue;
                }
                entry.chatsByInstanceId[resolvedInstanceId] = {
                    sessionKey: event.sessionKey,
                    scope: {
                        kind: 'document',
                        key: scopeKey,
                        title: null,
                        ...(parseTabId(entry.tabId) ? { tabId: parseTabId(entry.tabId)! } : {}),
                    },
                    instanceId: resolvedInstanceId,
                    model: entry.selection?.model ?? '',
                    items: [],
                    turn: null,
                };
                entry.sessionKeyByInstanceId[resolvedInstanceId] = event.sessionKey;
                current = entry.chatsByInstanceId[resolvedInstanceId]!;
            }
            if (current.sessionKey !== event.sessionKey) {
                continue;
            }
            if (event.type === 'turn') {
                current.turn = event.turn;
            } else if (event.type === 'item') {
                const index = current.items.findIndex((item) => item.id === event.item.id);
                if (index < 0) {
                    current.items.push(event.item);
                } else {
                    current.items[index] = event.item;
                }
            } else if (event.type === 'item-delta') {
                const item = current.items.find((candidate) => candidate.id === event.itemId);
                if (item) {
                    item.text += event.delta;
                }
            }
        }
    }

    const assistantBusyTabIds = computed<ReadonlySet<string>>(() => {
        const busy = new Set<string>();
        for (const entry of Object.values(entriesByTabId)) {
            if (entry.sending || Object.values(entry.chatsByInstanceId).some(isChatTurnActive)) {
                busy.add(entry.tabId);
            }
        }
        return busy;
    });

    function disposeTab(tabId: string) {
        if (tabId in entriesByTabId) {
            Reflect.deleteProperty(entriesByTabId, tabId);
        }
        const parsedTabId = parseTabId(tabId);
        if (parsedTabId === null) {
            return;
        }
        guardAsync(getAgentCapability().disposeAssistantTab({ tabId: parsedTabId }), {
            category: 'background-diagnostic',
            scope: 'agent',
            message: 'Failed to dispose assistant tab session',
        });
    }

    function clearAll() {
        for (const tabId of Object.keys(entriesByTabId)) {
            Reflect.deleteProperty(entriesByTabId, tabId);
        }
    }

    return {
        supported,
        enabled,
        instances,
        defaultSelection,
        entriesByTabId,
        assistantBusyTabIds,
        ensureEntry,
        syncEntryDocument,
        applyStateSnapshot,
        applyEvent,
        disposeTab,
        clearAll,
    };
}

/**
 * Provides one window-level per-tab assistant store and keeps a single
 * event subscription alive so background tabs receive streaming updates
 * even while another tab is active or the dock is closed.
 */
export function provideAssistantTabStore(options: { isEnabled: Readonly<Ref<boolean>> }) {
    const store = createAssistantTabStore();
    provide(assistantTabStoreKey, store);

    let unsubscribe: (() => void) | null = null;
    const attach = () => {
        if (unsubscribe) {
            return;
        }
        unsubscribe = getAgentCapability().onAssistantEvent((event) => {
            store.applyEvent(event);
        });
    };
    const detach = () => {
        unsubscribe?.();
        unsubscribe = null;
    };

    watch(
        () => options.isEnabled.value,
        (isEnabled) => {
            if (isEnabled) {
                attach();
            } else {
                detach();
                store.clearAll();
            }
        },
        { immediate: true },
    );

    onBeforeUnmount(() => {
        detach();
    });

    return store;
}

export function injectAssistantTabStore() {
    return inject(assistantTabStoreKey, null);
}
