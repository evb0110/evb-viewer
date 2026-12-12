import { cloneAssistantScope } from '@app/modules/agent-panel/utils/assistantScope';
import type { IAgentAssistantChatScope, TAgentAssistantPresetId } from '@contracts/agent';
import { assistantSessionKey, type IAssistantEvent, type IAssistantSelection, type IAssistantState } from '@contracts/assistant';
import { defaultWindow, useEventListener } from '@vueuse/core';
import { getAgentCapability } from '@app/utils/getAgentCapability';
import { getErrorMessage } from '@app/utils/error';
import { useRuntimeErrorReports } from '@app/composables/useRuntimeErrorReports';
import {
    createAssistantTabStore,
    injectAssistantTabStore,
    type IAssistantTimelineScrollState,
    type ITabAssistantStoreEntry,
} from '@app/composables/useAssistantTabStore';
import { captureAssistantFailure, type TAssistantFailureAction } from '@app/modules/agent-panel/utils/assistantFailure';
import { useTypedI18n } from '@app/composables/useTypedI18n';
import {
    persistAssistantSelection,
    readAssistantSelectionPreference,
    resolveAssistantSelection,
} from '@app/modules/agent-panel/utils/assistantSelectionPreference';
import { ASSISTANT_PRESETS } from '@app/modules/agent-panel/utils/assistantPresets';
import { useAssistantImageComposer } from '@app/modules/agent-panel/composables/useAssistantImageComposer';
import type { TAssistantComposerImage } from '@app/modules/agent-panel/utils/assistantImageAttachments';

export interface IAgentAssistantPanelControllerProps {
    activeTabId?: string | null | undefined;
    activeDocumentName?: string | null | undefined;
    chatScope?: IAgentAssistantChatScope | null | undefined;
    isChatScopePending?: boolean | undefined;
    width?: number | undefined;
    isResizing?: boolean | undefined;
}

const STANDALONE_TAB_KEY = '__standalone__';

export const useAgentAssistantPanelController = (props: Readonly<IAgentAssistantPanelControllerProps>) => {
    const { t } = useTypedI18n();
    const { reportRuntimeError } = useRuntimeErrorReports();
    const injectedStore = injectAssistantTabStore();
    const initialPreference = readAssistantSelectionPreference(defaultWindow?.localStorage);
    const store = injectedStore ?? createAssistantTabStore({ initialSelection: initialPreference });
    if (injectedStore && !store.defaultSelection.value && initialPreference) {
        store.defaultSelection.value = { ...initialPreference };
    }

    const activeTabKey = computed(() => props.activeTabId ?? props.chatScope?.tabId ?? STANDALONE_TAB_KEY);

    // Only keep a previous scope while the SAME tab is momentarily in opening/closing.
    // Switching to another tab never carries over the previous tab's scope.
    const scopeState = computed<{ tabKey: string; scope: IAgentAssistantChatScope | null }>((previous) => {
        const currentTabKey = activeTabKey.value;
        if (props.isChatScopePending) {
            if (previous && previous.tabKey === currentTabKey) {
                return previous;
            }
            return {
                tabKey: currentTabKey,
                scope: null,
            };
        }
        return {
            tabKey: currentTabKey,
            scope: props.chatScope ?? null,
        };
    });
    const scope = computed(() => scopeState.value.scope);

    const documentTitle = computed(() => scope.value?.title ?? props.activeDocumentName ?? null);

    watch(
        activeTabKey,
        (tabKey) => {
            store.ensureEntry(tabKey);
        },
        {
            immediate: true,
            flush: 'sync',
        },
    );

    watch(
        [activeTabKey, scope],
        ([tabKey, nextScope]) => {
            store.syncEntryDocument(tabKey, nextScope);
        },
        {
            immediate: true,
        },
    );

    function createFallbackEntry(tabId: string): ITabAssistantStoreEntry {
        return {
            tabId,
            documentInstanceId: null,
            scopeKey: null,
            selection: store.defaultSelection.value ? { ...store.defaultSelection.value } : null,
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

    const activeEntry = computed<ITabAssistantStoreEntry>(
        () => store.entriesByTabId[activeTabKey.value] ?? createFallbackEntry(activeTabKey.value),
    );
    const getMutableActiveEntry = () => store.ensureEntry(activeTabKey.value);

    function persistSelection(value: IAssistantSelection) {
        store.defaultSelection.value = { ...value };
        const failure = persistAssistantSelection(defaultWindow?.localStorage, value);
        if (failure) {
            reportRuntimeError(
                captureAssistantFailure(failure.error, {
                    action: 'switch-provider',
                    title: t('errors.settings.save'),
                }),
            );
        }
    }

    if (initialPreference) {
        persistSelection(initialPreference);
    }

    const selection = computed<IAssistantSelection | null>({
        get: () => activeEntry.value.selection,
        set: (next) => {
            getMutableActiveEntry().selection = next ? { ...next } : null;
            if (next) {
                persistSelection(next);
            }
        },
    });

    const sessionKey = computed(() => {
        if (!scope.value || !selection.value) {
            return null;
        }
        return (
            activeEntry.value.sessionKeyByInstanceId[selection.value.instanceId] ??
            assistantSessionKey(selection.value.instanceId, scope.value.key)
        );
    });

    const requestIdentity = computed(() => JSON.stringify([activeTabKey.value, scope.value, selection.value]));

    const chat = computed(() => {
        const instanceId = selection.value?.instanceId;
        if (!instanceId || !sessionKey.value) {
            return null;
        }
        const entryChat = activeEntry.value.chatsByInstanceId[instanceId] ?? null;
        return entryChat?.sessionKey === sessionKey.value ? entryChat : null;
    });

    const state = computed<IAssistantState>(() => ({
        supported: store.supported.value,
        enabled: store.enabled.value,
        instances: store.instances.value,
        selection: selection.value,
        chat: chat.value,
    }));

    const instance = computed(() => store.instances.value.find((item) => item.id === selection.value?.instanceId) ?? null);

    const draft = computed<string>({
        get: () => activeEntry.value.draft,
        set: (value) => {
            getMutableActiveEntry().draft = value;
        },
    });
    const composerImages = computed<TAssistantComposerImage[]>({
        get: () => activeEntry.value.composerImages,
        set: (value) => {
            getMutableActiveEntry().composerImages = value;
        },
    });
    const composerError = computed<string>({
        get: () => activeEntry.value.composerError,
        set: (value) => {
            getMutableActiveEntry().composerError = value;
        },
    });
    const busyAction = computed<string | null>({
        get: () => activeEntry.value.busyAction,
        set: (value) => {
            getMutableActiveEntry().busyAction = value;
        },
    });
    const sending = computed<boolean>({
        get: () => activeEntry.value.sending,
        set: (value) => {
            getMutableActiveEntry().sending = value;
        },
    });
    const interrupting = computed<boolean>({
        get: () => activeEntry.value.interrupting,
        set: (value) => {
            getMutableActiveEntry().interrupting = value;
        },
    });

    const scrollState = computed<IAssistantTimelineScrollState | null>(() => {
        const key = sessionKey.value;
        const scrollBySessionKey = activeEntry.value.scrollBySessionKey;
        return key ? (toRaw(scrollBySessionKey)[key] ?? null) : null;
    });

    function updateScrollState(next: IAssistantTimelineScrollState) {
        const key = sessionKey.value;
        if (!key) {
            return;
        }
        toRaw(getMutableActiveEntry().scrollBySessionKey)[key] = next;
    }

    const imageComposer = useAssistantImageComposer({
        composerImages,
        composerError,
        t,
    });
    const running = computed(() => Boolean(chat.value?.turn && !['idle', 'done', 'failed', 'cancelled'].includes(chat.value.turn.phase)));
    const hasPayload = computed(() => Boolean(draft.value.trim() || composerImages.value.length));
    const providerDisabledReason = computed(() => {
        if (props.isChatScopePending) {
            return t('assistant.documentPending');
        }
        if (!scope.value) {
            return t('assistant.noDocumentDescription');
        }
        if (!store.supported.value) {
            return t('assistant.unsupportedTitle');
        }
        if (!instance.value) {
            return t('assistant.instanceMissing');
        }
        if (!store.enabled.value || !instance.value.enabled || instance.value.state === 'disabled') {
            return t('assistant.instanceDisabled');
        }
        if (instance.value.state === 'missing') {
            return instance.value.message ?? t('assistant.instanceMissing');
        }
        if (instance.value.auth === 'unauthenticated') {
            return instance.value.message ?? t('assistant.signInRequired');
        }
        return '';
    });
    const sendDisabledReason = computed(
        () =>
            providerDisabledReason.value ||
            (imageComposer.isImageIngestionPending.value ? t('assistant.preparingImages') : '') ||
            (sending.value ? t('assistant.sending') : '') ||
            (!hasPayload.value ? t('assistant.emptyDraft') : ''),
    );

    function resolveEntrySelection(
        entry: ITabAssistantStoreEntry,
        nextInstances: IAssistantState['instances'],
        fallback: IAssistantSelection | null,
    ) {
        const resolved = resolveAssistantSelection(entry.selection, nextInstances, fallback);
        if (JSON.stringify(resolved) !== JSON.stringify(entry.selection)) {
            entry.selection = resolved ? { ...resolved } : null;
            if (resolved) {
                persistSelection(resolved);
            }
        }
    }

    function applyState(entry: ITabAssistantStoreEntry, next: IAssistantState) {
        const instanceId = entry.selection?.instanceId ?? next.selection?.instanceId ?? null;
        store.applyStateSnapshot(entry.tabId, instanceId, next);
        resolveEntrySelection(entry, next.instances, next.selection);
    }

    function handleStandaloneEvent(event: IAssistantEvent) {
        store.applyEvent(event);
        if (event.type === 'instances') {
            resolveEntrySelection(getMutableActiveEntry(), event.instances, store.defaultSelection.value);
        }
    }

    watch(
        () => store.instances.value,
        (nextInstances) => {
            if (nextInstances.length > 0) {
                resolveEntrySelection(getMutableActiveEntry(), nextInstances, store.defaultSelection.value);
            }
        },
    );

    function reportFailure(error: unknown, action: TAssistantFailureAction) {
        reportRuntimeError(
            captureAssistantFailure(error, {
                action,
                title: t('assistant.runtimeErrorTitle'),
                description: getErrorMessage(error),
                section: 'assistant',
            }),
        );
    }

    async function run(entry: ITabAssistantStoreEntry, action: 'reset' | 'login' | 'cancel', callback: () => Promise<void>) {
        if (entry.busyAction) {
            return;
        }
        entry.busyAction = action;
        const ownerTabKey = entry.tabId;
        try {
            await callback();
        } catch (error) {
            if (mounted && ownerTabKey === activeTabKey.value) {
                reportFailure(error, action);
            }
        } finally {
            entry.busyAction = null;
        }
    }

    // A reset or a newer refresh retires the replies of earlier refreshes for that tab.
    const refreshSerialByTab = new Map<string, number>();
    async function refresh(probe = false) {
        const entry = getMutableActiveEntry();
        const tabKey = entry.tabId;
        const identity = requestIdentity.value;
        const serial = (refreshSerialByTab.get(tabKey) ?? 0) + 1;
        refreshSerialByTab.set(tabKey, serial);
        try {
            const next = await getAgentCapability().getAssistantState({
                scope: scope.value ? cloneAssistantScope(scope.value) : null,
                ...(entry.selection ? { selection: { ...entry.selection } } : {}),
                probe,
            });
            if (mounted && serial === refreshSerialByTab.get(tabKey) && identity === requestIdentity.value) {
                applyState(entry, next);
            }
        } catch (error) {
            if (mounted && serial === refreshSerialByTab.get(tabKey) && identity === requestIdentity.value) {
                reportFailure(error, 'refresh');
            }
        }
    }

    /**
     * Sends the composer's draft, or an explicit payload (retry, preset). Only
     * a composer send clears the composer, so a retry keeps what is being typed.
     */
    async function send(payload?: { text: string; attachments: readonly TAssistantComposerImage[]; presetId?: TAgentAssistantPresetId }) {
        const entry = getMutableActiveEntry();
        const fromComposer = payload === undefined;
        const text = payload ? payload.text : entry.draft.trim();
        const attachments = payload ? payload.attachments : entry.composerImages;
        const presetId = payload?.presetId;
        if (
            providerDisabledReason.value ||
            entry.sending ||
            imageComposer.isImageIngestionPending.value ||
            !scope.value ||
            !entry.selection ||
            (!text && !attachments.length)
        ) {
            return;
        }
        const currentInstanceId = entry.selection.instanceId;
        const ownerKey = sessionKey.value;
        const currentChat = entry.chatsByInstanceId[currentInstanceId] ?? null;
        const existingSystemIds = new Set(currentChat?.items.filter((item) => item.kind === 'system').map((item) => item.id));
        const hasNewSystemItem = (next: IAssistantState['chat']) =>
            Boolean(next && next.items.some((item) => item.kind === 'system' && !existingSystemIds.has(item.id)));
        const reportRefusal = (message: string) =>
            reportRuntimeError(
                captureAssistantFailure(new Error(message), {
                    action: 'send',
                    title: t('assistant.runtimeErrorTitle'),
                    description: message,
                    section: 'assistant',
                }),
            );
        const request = {
            text,
            attachments: attachments.map(({ previewDataUrl: _preview, ...image }) => image),
            scope: cloneAssistantScope(scope.value),
            selection: { ...entry.selection },
            ...(presetId ? { presetId } : {}),
        };
        entry.sending = true;
        if (fromComposer) {
            entry.draft = '';
            entry.composerImages = [];
            entry.composerError = '';
            imageComposer.invalidatePendingImageIngestion();
        }
        try {
            const result = await getAgentCapability().sendAssistantMessage(request);
            const pushedChat = entry.chatsByInstanceId[currentInstanceId] ?? null;
            const hasReturnedReply = hasNewSystemItem(result.state.chat);
            const hasPushedReply = hasNewSystemItem(pushedChat);
            const hasReply = hasReturnedReply || hasPushedReply;
            applyState(entry, result.state);
            // A failure already pushed is newer than a snapshot that lacks it.
            if (hasPushedReply && !hasReturnedReply && pushedChat) {
                entry.chatsByInstanceId[currentInstanceId] = pushedChat;
            }
            if (!result.ok && !hasReply && result.error && mounted && entry.tabId === activeTabKey.value) {
                reportRefusal(result.error.message);
            }
            if (fromComposer && !result.ok && !hasReply && !entry.draft && !entry.composerImages.length) {
                entry.draft = text;
                entry.composerImages = attachments.map((image) => ({ ...image }));
            }
        } catch (error) {
            const latestChat = entry.chatsByInstanceId[currentInstanceId] ?? null;
            if (mounted && ownerKey === sessionKey.value && !hasNewSystemItem(latestChat)) {
                reportRefusal(getErrorMessage(error));
            }
            if (fromComposer && !entry.draft && !entry.composerImages.length) {
                entry.draft = text;
                entry.composerImages = attachments.map((image) => ({ ...image }));
            }
        } finally {
            entry.sending = false;
        }
    }

    /** Resends the user message of the failed turn, with its images. */
    async function retry(turnId: string | null) {
        const items = chat.value?.items ?? [];
        // Rows saved before turn ids existed retry the latest message; a row with
        // a turn id retries only that turn's own message.
        const user =
            turnId === null
                ? items.findLast((item) => item.kind === 'user')
                : items.findLast((item) => item.kind === 'user' && item.turnId === turnId);
        if (user) {
            await send({
                text: user.text,
                attachments: user.attachments ?? [],
            });
        }
    }

    async function interrupt() {
        const entry = getMutableActiveEntry();
        if (!scope.value || !entry.selection || entry.interrupting || chat.value?.turn?.phase === 'interrupting') {
            return;
        }
        entry.interrupting = true;
        const ownerTabKey = entry.tabId;
        try {
            const next = await getAgentCapability().interruptAssistant({
                scope: cloneAssistantScope(scope.value),
                instanceId: entry.selection.instanceId,
            });
            applyState(entry, next);
        } catch (error) {
            if (mounted && ownerTabKey === activeTabKey.value) {
                reportFailure(error, 'interrupt');
            }
        } finally {
            entry.interrupting = false;
        }
    }

    function reset() {
        const entry = getMutableActiveEntry();
        if (!scope.value || !entry.selection) {
            return;
        }
        const request = {
            scope: cloneAssistantScope(scope.value),
            instanceId: entry.selection.instanceId,
        };
        refreshSerialByTab.set(entry.tabId, (refreshSerialByTab.get(entry.tabId) ?? 0) + 1);
        void run(entry, 'reset', async () => {
            const next = await getAgentCapability().resetAssistantChat(request);
            applyState(entry, next);
            entry.draft = '';
            entry.composerImages = [];
            entry.composerError = '';
            imageComposer.invalidatePendingImageIngestion();
        });
    }

    const presetLabel = (id: TAgentAssistantPresetId) =>
        t(
            id === 'add-bookmarks'
                ? 'assistant.presetAddBookmarks'
                : id === 'number-pages'
                  ? 'assistant.presetNumberPages'
                  : 'assistant.presetCheckOcr',
        );

    function sendPreset(id: TAgentAssistantPresetId) {
        void send({
            text: presetLabel(id),
            attachments: [],
            presetId: id,
        });
    }

    let mounted = false;
    let unsubscribeStandalone: (() => void) | undefined;

    watch([requestIdentity, activeTabKey], ([identity, tabKey], [previousIdentity, previousTabKey]) => {
        if (tabKey !== previousTabKey) {
            imageComposer.invalidatePendingImageIngestion();
            imageComposer.closeExpandedImage();
        }
        if (identity !== previousIdentity && mounted) {
            void refresh();
        }
    });

    onMounted(() => {
        mounted = true;
        if (!injectedStore) {
            unsubscribeStandalone = getAgentCapability().onAssistantEvent(handleStandaloneEvent);
        }
        void refresh(true);
    });
    onBeforeUnmount(() => {
        mounted = false;
        unsubscribeStandalone?.();
        imageComposer.invalidatePendingImageIngestion();
    });
    useEventListener(defaultWindow, 'keydown', imageComposer.handleExpandedImageKeydown);

    return {
        t,
        state,
        scope,
        documentTitle,
        sessionKey,
        selection,
        instance,
        chat,
        draft,
        composerImages,
        composerError,
        busyAction,
        sending,
        interrupting,
        running,
        hasPayload,
        providerDisabledReason,
        sendDisabledReason,
        scrollState,
        updateScrollState,
        refresh,
        send,
        retry,
        interrupt,
        reset,
        presetLabel,
        sendPreset,
        presets: ASSISTANT_PRESETS,
        ...imageComposer,
    };
};
