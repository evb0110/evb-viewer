import { READER_COMMANDS } from '@contracts/readerCommands';
import type { IReaderCommandSurface, TReaderCommandId, TReaderCommandMap } from '@contracts/readerCommands';

export type { IReaderCommandSurface, TReaderCommandId, TReaderCommandMap } from '@contracts/readerCommands';

const allCommands = Object.fromEntries(READER_COMMANDS.map((command) => [command, true])) as TReaderCommandMap;

/** Commands that exist only where the runtime can run them. */
export interface IReaderToolbarCapabilities {
    ocr: boolean;
    scanCleanup: boolean;
}

// The toolbar's commands depend only on what the runtime can do. Document state
// disables commands but never adds or removes them, so the toolbar keeps its
// layout when a tab opens or closes a document.
export function createReaderToolbarSurface(capabilities: IReaderToolbarCapabilities) {
    const menu = Object.freeze({
        ...allCommands,
        ocr: capabilities.ocr,
        'scan-cleanup': capabilities.scanCleanup,
    });

    return Object.freeze({
        inline: Object.freeze({
            ...menu,
            'open-file': false,
            'capture-region': false,
            'continuous-scroll': false,
            crop: false,
            'export-docx': false,
            ocr: false,
            'scan-cleanup': false,
            'toggle-text-review': false,
            'optimize-pdf-for-interaction': false,
            'print-current-page': false,
        }),
        menu,
    }) satisfies IReaderCommandSurface;
}

export const DESKTOP_EDITOR_READER_COMMAND_SURFACE = createReaderToolbarSurface({
    ocr: true,
    scanCleanup: true,
});

export function isReaderCommandInline(surface: IReaderCommandSurface | null | undefined, command: TReaderCommandId) {
    return (surface ?? DESKTOP_EDITOR_READER_COMMAND_SURFACE).inline[command];
}

export function isReaderCommandInMenu(surface: IReaderCommandSurface | null | undefined, command: TReaderCommandId) {
    return (surface ?? DESKTOP_EDITOR_READER_COMMAND_SURFACE).menu[command];
}
