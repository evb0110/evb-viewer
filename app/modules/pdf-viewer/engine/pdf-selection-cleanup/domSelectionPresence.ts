interface IDomSelectionPresenceState {
    mayHaveSelection: boolean;
}

const presenceByDocument = new WeakMap<Document, IDomSelectionPresenceState>();

function getRangeAt(selection: Selection, index: number) {
    try {
        return selection.getRangeAt(index);
    } catch {
        return null;
    }
}

/**
 * Checks whether a DOM Selection has at least one non-collapsed Range without
 * reading `selection.isCollapsed`, which triggers a synchronous Blink style
 * and layout tree flush across dirty text-layer spans.
 */
export function hasActiveDomSelection(selection: Selection | null | undefined): selection is Selection {
    if (!selection || selection.rangeCount === 0) {
        return false;
    }
    for (let index = 0; index < selection.rangeCount; index += 1) {
        const range = getRangeAt(selection, index);
        if (range && !range.collapsed) {
            return true;
        }
    }
    return false;
}

function getOrAttachPresenceState(doc: Document): IDomSelectionPresenceState {
    const existing = presenceByDocument.get(doc);
    if (existing) {
        return existing;
    }

    const state: IDomSelectionPresenceState = { mayHaveSelection: true };
    presenceByDocument.set(doc, state);

    const markMayHaveSelection = () => {
        state.mayHaveSelection = true;
    };

    // `selectstart` fires synchronously when user selection starts, closing the
    // async gap before `selectionchange`. Capture listeners on pointerdown and
    // keydown also re-arm checks even if a child stops propagation.
    doc.addEventListener('selectstart', markMayHaveSelection, { capture: true, passive: true });
    doc.addEventListener('selectionchange', markMayHaveSelection, { passive: true });
    doc.addEventListener('pointerdown', markMayHaveSelection, { capture: true, passive: true });
    doc.addEventListener('keydown', markMayHaveSelection, { capture: true, passive: true });

    return state;
}

/**
 * Returns the document's active non-collapsed Selection when one may exist.
 *
 * In Chromium/Blink, reading `selection.rangeCount` triggers synchronous
 * `UpdateStyleAndLayout` across dirty text-layer spans. Once a live check
 * confirms no active selection exists, subsequent render/teardown callers skip
 * touching `Selection` until user input or a selection event re-arms the gate.
 */
export function getActiveDomSelectionIfPresent(doc?: Document | null): Selection | null {
    const targetDocument = doc ?? (typeof document === 'undefined' ? null : document);
    if (!targetDocument) {
        return null;
    }

    const state = getOrAttachPresenceState(targetDocument);
    if (!state.mayHaveSelection) {
        return null;
    }

    const selection = targetDocument.getSelection();
    if (!hasActiveDomSelection(selection)) {
        state.mayHaveSelection = false;
        return null;
    }

    return selection;
}
