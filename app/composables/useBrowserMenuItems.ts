import type { TSharePdfState } from '@app/types/workspaceExpose';
import {
    dispatchBrowserMenuEvent,
    onBrowserMenuDocumentStateChange,
    readBrowserMenuDocumentState,
    type TBrowserMenuEventArgs,
    type TBrowserMenuEventName,
} from '@app/platform/browserMenuBar';

export interface IBrowserMenuCommandItem {
    label: string;
    icon?: string;
    slot?: string;
    disabled?: boolean;
    shortcut?: string;
    loading?: boolean;
    type?: 'checkbox';
    checked?: boolean;
    class?: string;
    submenuId?: string;
    searchText?: string;
    isCurrent?: boolean;
    compactTab?: { paneId: string; tabId: string };
    onSelect: (event?: Event) => void;
}

interface IMenuEventItemOptions {
    disabled?: boolean;
    shortcut?: string;
    slot?: string;
    loading?: boolean;
    /** A checkbox or radio entry of desktop's menu: shown with its check. */
    checked?: boolean;
}

export function useBrowserMenuItems(close: () => void) {
    const { t } = useTypedI18n();
    const menuState = shallowRef(readBrowserMenuDocumentState());
    onScopeDispose(
        onBrowserMenuDocumentStateChange((state) => {
            menuState.value = state;
        }),
    );
    /** An entry of desktop's menu: it sends the platform menu event desktop's item sends. */
    function createMenuEventItem<TName extends TBrowserMenuEventName>(
        name: TName,
        label: string,
        icon?: string,
        options: IMenuEventItemOptions = {},
        ...args: TBrowserMenuEventArgs[TName]
    ): IBrowserMenuCommandItem {
        const item: IBrowserMenuCommandItem = {
            label,
            onSelect: () => {
                dispatchBrowserMenuEvent(name, ...args);
                close();
            },
        };
        if (icon !== undefined) {
            item.icon = icon;
        }
        if (options.disabled !== undefined) {
            item.disabled = options.disabled;
        }
        if (options.shortcut !== undefined) {
            item.shortcut = options.shortcut;
        }
        if (options.slot !== undefined) {
            item.slot = options.slot;
        }
        if (options.loading !== undefined) {
            item.loading = options.loading;
        }
        if (options.checked !== undefined) {
            item.type = 'checkbox';
            item.checked = options.checked;
            if (options.checked) {
                item.class = 'is-active';
            }
        }
        return item;
    }

    function sharePdfItems(state: TSharePdfState | undefined) {
        if (!state) {
            return [];
        }
        return [
            createMenuEventItem('onMenuSharePdf', t('localPdf.shareCurrent'), 'i-ph-share-network', {
                disabled: state !== 'ready',
                loading: state === 'sharing',
            }),
        ];
    }

    return { menuState, createMenuEventItem, sharePdfItems };
}
