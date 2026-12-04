export interface IDocumentPickerSelection {
    readonly fileName: string | null;
    readonly fileCount: number;
}

type TDocumentPickerSelectionListener = (selection: IDocumentPickerSelection) => void;

const documentPickerSelectionListeners = new Set<TDocumentPickerSelectionListener>();

/** Notifies an active picker caller right after OS selection so loaders start before storage/Wasm work. */
export function notifyDocumentPickerSelection(selection: IDocumentPickerSelection) {
    for (const listener of documentPickerSelectionListeners) {
        listener(selection);
    }
}

export function onDocumentPickerSelection(listener: TDocumentPickerSelectionListener) {
    documentPickerSelectionListeners.add(listener);
    return () => {
        documentPickerSelectionListeners.delete(listener);
    };
}
