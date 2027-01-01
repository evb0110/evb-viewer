/** The text position under a viewport point. Older supported Safari versions know only the older `caretRangeFromPoint`. */
export function caretFromPoint(x: number, y: number): { node: Node; offset: number } | null {
    const position = document.caretPositionFromPoint?.(x, y);
    if (position) {
        return { node: position.offsetNode, offset: position.offset };
    }
    const range = document.caretRangeFromPoint?.(x, y);
    return range ? { node: range.startContainer, offset: range.startOffset } : null;
}
