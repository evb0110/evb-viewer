/**
 * Which window delivers a completed output. The journal is shared by every window, and several can ask
 * for it at once after a restart; the first to ask opens the output. The claim outlasts the acknowledgement,
 * because another window may have read the journal just before it, and ends with the window.
 */
export function createCompletedOutputClaims() {
    const windows = new Map<string, number>();
    return {
        /** Whether `windowId` delivers `path`; true again when the same window asks after a reload. */
        claim(path: string, windowId: number) {
            const owner = windows.get(path) ?? windowId;
            windows.set(path, owner);
            return owner === windowId;
        },
        release(windowId: number) {
            for (const [path, owner] of windows) {
                if (owner === windowId) {
                    windows.delete(path);
                }
            }
        },
    };
}
