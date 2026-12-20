import type { InjectionKey, Ref } from 'vue';

/** New Whiteboard, which the app shell provides to the panels of every document view. */
export const newWhiteboardCommandKey: InjectionKey<() => Promise<boolean>> = Symbol('new-whiteboard-command');

/** What a document view offers its panels when it shows a whiteboard. */
export interface IWhiteboardViewCommands {
    readonly isWhiteboard: Readonly<Ref<boolean>>;
    /** Appends a blank page and shows it. */
    addPage: () => Promise<void>;
}

export const whiteboardViewCommandsKey: InjectionKey<IWhiteboardViewCommands> = Symbol('whiteboard-view-commands');

export function useWhiteboardCommands() {
    return {
        openNewWhiteboard: inject(newWhiteboardCommandKey, null),
        view: inject(whiteboardViewCommandsKey, null),
    };
}
