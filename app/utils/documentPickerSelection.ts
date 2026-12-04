export interface IDocumentPickerSelection {
    readonly fileName: string | null;
    readonly fileCount: number;
}

type TDocumentPickerSelectionListener = (selection: IDocumentPickerSelection) => void;

// Stack of active picker listeners; only the innermost picker invocation that
// just returned from the OS dialog consumes the selection, and it is removed
// immediately so subsequent picks in other tabs cannot notify an in-flight import.
const documentPickerSelectionStack: TDocumentPickerSelectionListener[] = [];

/** Notifies the active picker caller right after OS selection so loaders start before storage/Wasm work. */
export function notifyDocumentPickerSelection(selection: IDocumentPickerSelection) {
    const listener = documentPickerSelectionStack.pop();
    listener?.(selection);
}

export function onDocumentPickerSelection(listener: TDocumentPickerSelectionListener) {
    documentPickerSelectionStack.push(listener);
    return () => {
        const index = documentPickerSelectionStack.lastIndexOf(listener);
        if (index >= 0) {
            documentPickerSelectionStack.splice(index, 1);
        }
    };
}
