import type { TTranslationKey } from '@i18n-app';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { isMacClientPlatform } from '@app/utils/clientPlatform';

export { isMacPlatformHint } from '@app/utils/clientPlatform';

type TModifier = 'mod' | 'shift' | 'alt';

interface IShortcutDef {
    key: string;
    modifiers: TModifier[];
    nonMacOverride?: {
        key: string;
        modifiers: TModifier[];
    };
    /** Present only in the desktop runtime; browser leaves these keys to the browser. */
    desktopOnly?: true;
    /** Listed in Settings' shortcut reference under this label. */
    helpLabelKey?: TTranslationKey;
}

const SHORTCUTS = {
    openFile: {
        key: 'O',
        modifiers: ['mod'],
        helpLabelKey: 'toolbar.openPdf',
    },
    save: {
        key: 'S',
        modifiers: ['mod'],
        helpLabelKey: 'toolbar.save',
    },
    saveAs: {
        key: 'S',
        modifiers: ['mod', 'shift'],
        helpLabelKey: 'toolbar.saveAs',
    },
    print: {
        key: 'P',
        modifiers: ['mod'],
    },
    toggleSidebar: {
        key: 'B',
        modifiers: ['mod'],
    },
    search: {
        key: 'F',
        modifiers: ['mod'],
        helpLabelKey: 'documentSourceSidebar.searchPlaceholder',
    },
    navigateBack: {
        key: '[',
        modifiers: ['mod'],
        nonMacOverride: {
            key: '\u2190',
            modifiers: ['alt'],
        },
        desktopOnly: true,
        helpLabelKey: 'toolbar.navigateBack',
    },
    navigateForward: {
        key: ']',
        modifiers: ['mod'],
        nonMacOverride: {
            key: '\u2192',
            modifiers: ['alt'],
        },
        desktopOnly: true,
        helpLabelKey: 'toolbar.navigateForward',
    },
    undo: {
        key: 'Z',
        modifiers: ['mod'],
    },
    redo: {
        key: 'Z',
        modifiers: ['mod', 'shift'],
        nonMacOverride: {
            key: 'Y',
            modifiers: ['mod'],
        },
    },
    exportDocx: {
        key: 'E',
        modifiers: ['mod', 'shift'],
    },
    insertImageFromFile: {
        key: 'I',
        modifiers: ['mod', 'shift'],
    },
    pasteImageFromClipboard: {
        key: 'V',
        modifiers: ['mod', 'shift'],
    },
    fitWidth: {
        key: '1',
        modifiers: ['mod'],
        helpLabelKey: 'zoom.fitWidth',
    },
    fitHeight: {
        key: '2',
        modifiers: ['mod'],
        helpLabelKey: 'zoom.fitHeight',
    },
    zoomIn: {
        key: '=',
        modifiers: ['mod'],
        helpLabelKey: 'zoom.zoomIn',
    },
    zoomOut: {
        key: '\u2212',
        modifiers: ['mod'],
        helpLabelKey: 'zoom.zoomOut',
    },
    actualSize: {
        key: '0',
        modifiers: ['mod'],
        helpLabelKey: 'settings.actualSize',
    },
    cut: {
        key: 'X',
        modifiers: ['mod'],
        helpLabelKey: 'menu.cut',
    },
    copy: {
        key: 'C',
        modifiers: ['mod'],
        helpLabelKey: 'menu.copy',
    },
    paste: {
        key: 'V',
        modifiers: ['mod'],
        helpLabelKey: 'menu.paste',
    },
    selectAll: {
        key: 'A',
        modifiers: ['mod'],
        helpLabelKey: 'menu.selectAll',
    },
    newPaneRight: {
        key: '\\',
        modifiers: ['mod'],
    },
    toggleMaximizePane: {
        key: '\u21A9',
        modifiers: ['mod', 'shift'],
        nonMacOverride: {
            key: 'Enter',
            modifiers: ['mod', 'shift'],
        },
        helpLabelKey: 'menu.maximizePane',
    },
    togglePenTabletMode: {
        key: 'D',
        modifiers: ['mod', 'shift'],
        helpLabelKey: 'annotations.penTabletMode',
    },
    newWhiteboard: {
        key: 'B',
        modifiers: ['mod', 'shift'],
        // Browsers keep Shift+Command+B for their bookmarks bar.
        desktopOnly: true,
        helpLabelKey: 'menu.newWhiteboard',
    },
} as const satisfies Record<string, IShortcutDef>;

export type TShortcutName = keyof typeof SHORTCUTS;

function createShortcutRecord<TValue>(createValue: (name: TShortcutName, def: IShortcutDef) => TValue) {
    const entries = Object.entries(SHORTCUTS).map(([name, def]) => [name, createValue(name as TShortcutName, def)]);
    return Object.fromEntries(entries) as Record<TShortcutName, TValue>;
}

function resolveModifierLabel(m: TModifier, isMac: boolean): string {
    if (m === 'mod') {
        return isMac ? '\u2318' : 'Ctrl';
    }
    if (m === 'alt') {
        return isMac ? '\u2325' : 'Alt';
    }
    return isMac ? '\u21E7' : 'Shift';
}

function getOrderedModifiers(modifiers: TModifier[], isMac: boolean) {
    if (!isMac) {
        return modifiers;
    }

    const macModifierOrder: TModifier[] = ['alt', 'shift', 'mod'];

    return [...modifiers].sort((a, b) => macModifierOrder.indexOf(a) - macModifierOrder.indexOf(b));
}

function shortcutKeyParts(def: IShortcutDef, isMac: boolean) {
    const activeDef = !isMac && def.nonMacOverride ? def.nonMacOverride : def;
    return [...getOrderedModifiers(activeDef.modifiers, isMac).map((m) => resolveModifierLabel(m, isMac)), activeDef.key];
}

export function getShortcutLabels(isMac = isMacClientPlatform(), isDesktop = false) {
    return createShortcutRecord((_, def) => (def.desktopOnly && !isDesktop ? '' : shortcutKeyParts(def, isMac).join(isMac ? '' : '+')));
}

/** The labels Settings' shortcut reference uses, each one without parameters. */
type TShortcutHelpLabelKey = {
    [TName in TShortcutName]: (typeof SHORTCUTS)[TName] extends { helpLabelKey: infer TKey } ? TKey : never;
}[TShortcutName];

/** Settings' shortcut reference: the shortcuts with a help label, in registry order. */
export function getShortcutHelpItems(isMac = isMacClientPlatform(), isDesktop = false) {
    return Object.values<IShortcutDef>(SHORTCUTS).flatMap((def) =>
        def.helpLabelKey === undefined || (def.desktopOnly && !isDesktop)
            ? []
            : [
                  {
                      labelKey: def.helpLabelKey as TShortcutHelpLabelKey,
                      keys: shortcutKeyParts(def, isMac),
                  },
              ],
    );
}

/** The client platform, known once mounted, so server and first render agree. */
function useMountedIsMac() {
    const isMac = ref(false);
    onMounted(() => {
        isMac.value = isMacClientPlatform();
    });
    return isMac;
}

export const useShortcutHelpItems = () => {
    const isMac = useMountedIsMac();
    const { isDesktopRuntime } = useRuntimeEnvironment();
    return computed(() => getShortcutHelpItems(isMac.value, isDesktopRuntime.value));
};

export const useShortcutLabels = () => {
    const isMac = useMountedIsMac();
    const { isDesktopRuntime } = useRuntimeEnvironment();
    return computed(() => getShortcutLabels(isMac.value, isDesktopRuntime.value));
};
