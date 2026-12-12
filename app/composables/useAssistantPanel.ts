import type { InjectionKey, Ref } from 'vue';

export interface IAssistantPanelInputs {
    /** Turned on for this runtime and not hidden by zen mode. */
    isEnabled: Readonly<Ref<boolean>>;
    hasActiveDocument: Readonly<Ref<boolean>>;
    /** Owning tab id for independent per-tab drawer state. */
    activeTabId?: Readonly<Ref<string | null>> | undefined;
}

interface IAssistantPanelProvided extends IAssistantPanelInputs {
    openByTabId: Ref<Record<string, boolean>>;
}

const DEFAULT_TAB_KEY = '__default__';
const assistantPanelInputsKey: InjectionKey<IAssistantPanelProvided> = Symbol('assistant-panel-inputs');

function createAssistantPanelBindings(panelInputs: IAssistantPanelProvided | null) {
    const fallbackOpenByTabId = useState<Record<string, boolean>>('assistant-panel:open-by-tab', () => ({}));
    const openByTabId = panelInputs?.openByTabId ?? fallbackOpenByTabId;
    const currentTabKey = computed(() => panelInputs?.activeTabId?.value ?? DEFAULT_TAB_KEY);
    const isEnabled = computed(() => panelInputs?.isEnabled.value === true);
    const isAvailable = computed(() => isEnabled.value && panelInputs?.hasActiveDocument.value === true);

    const setCurrentTabOpen = (value: boolean) => {
        const key = currentTabKey.value;
        if (value) {
            if (!isAvailable.value) {
                return;
            }
            if (!openByTabId.value[key]) {
                openByTabId.value = {
                    ...openByTabId.value,
                    [key]: true,
                };
            }
            return;
        }
        if (key in openByTabId.value) {
            const { [key]: _removed, ...rest } = openByTabId.value;
            openByTabId.value = rest;
        }
    };

    const isOpen = computed({
        get: () => Boolean(openByTabId.value[currentTabKey.value]),
        set: setCurrentTabOpen,
    });

    const open = () => {
        setCurrentTabOpen(true);
    };

    const close = () => {
        setCurrentTabOpen(false);
    };

    const toggle = () => {
        if (isOpen.value) {
            close();
        } else {
            open();
        }
    };

    const closeTab = (tabId: string) => {
        if (tabId in openByTabId.value) {
            const { [tabId]: _removed, ...rest } = openByTabId.value;
            openByTabId.value = rest;
        }
    };

    const closeAll = () => {
        if (Object.keys(openByTabId.value).length > 0) {
            openByTabId.value = {};
        }
    };

    return {
        isOpen,
        isEnabled,
        isAvailable,
        open,
        close,
        toggle,
        closeTab,
        closeAll,
    };
}

/** Called by the workspace shell to provide its live assistant inputs to descendants. */
export const provideAssistantPanel = (inputs: IAssistantPanelInputs) => {
    const provided: IAssistantPanelProvided = {
        ...inputs,
        openByTabId: shallowRef<Record<string, boolean>>({}),
    };
    provide(assistantPanelInputsKey, provided);
    return createAssistantPanelBindings(provided);
};

/** Reads the shell's assistant panel state, remaining safely disabled without a provider. */
export const useAssistantPanel = () => {
    return createAssistantPanelBindings(inject(assistantPanelInputsKey, null));
};
