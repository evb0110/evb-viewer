export function isReleasedPointerCapture(event: Pick<PointerEvent, 'type' | 'pointerType' | 'buttons'>) {
    // On macOS, Chromium can drop capture on a final move with released
    // buttons, before it delivers pointerup. A tablet pen lift does this
    // routinely. That sequence completes the gesture.
    return event.type === 'lostpointercapture' && (event.pointerType === 'mouse' || event.pointerType === 'pen') && event.buttons === 0;
}
