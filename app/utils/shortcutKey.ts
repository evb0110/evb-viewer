export interface IShortcutModifierEvent {
    readonly altKey?: boolean;
    readonly ctrlKey?: boolean;
    readonly metaKey?: boolean;
    readonly shiftKey?: boolean;
}

/** True when no modifier key (Alt, Ctrl, Meta, Shift) is held. */
export function hasNoShortcutModifiers(event: IShortcutModifierEvent) {
    return !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
}

/**
 * True when exactly one command modifier (Ctrl or Meta) is held, Alt is not
 * held, and Shift matches `shift` (default false). Rejecting simultaneous
 * Ctrl+Meta and unexpected Shift keeps renderer shortcuts aligned with native
 * menu accelerators.
 */
export function hasCommandShortcutModifiers(event: IShortcutModifierEvent, options: { readonly shift?: boolean } = {}) {
    const shift = options.shift ?? false;
    return Boolean(event.ctrlKey) !== Boolean(event.metaKey) && !event.altKey && Boolean(event.shiftKey) === shift;
}

/**
 * The key a Ctrl/Cmd shortcut names, lower-cased. Chromium reports the active
 * layout's character in `event.key`, so with a Cyrillic or Greek layout Ctrl+F
 * arrives as `а` or `φ`. A letter outside the Latin script falls back to the
 * physical key, as desktop menu accelerators do; a Latin layout such as AZERTY,
 * Dvorak or BÉPO keeps the letter it types, accented or not.
 */
export function readShortcutKey(event: { readonly key: string; readonly code?: string }) {
    const key = event.key.toLowerCase();
    if (!/^\p{L}$/u.test(key) || /^\p{Script=Latin}$/u.test(key)) {
        return key;
    }
    const physicalLetter = /^Key([A-Z])$/.exec(event.code ?? '')?.[1];
    return physicalLetter ? physicalLetter.toLowerCase() : key;
}
