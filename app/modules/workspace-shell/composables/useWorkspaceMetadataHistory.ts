import { assertNever } from '@contracts/assertNever';
import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { isEqual } from 'es-toolkit/predicate';
import type { IWorkspaceCommandSink } from '@app/types/workspaceCommand';

interface IWorkspaceMetadataSnapshot {
    bookmarkItems: IPdfBookmarkEntry[];
    pageLabelRanges: IPdfPageLabelRange[];
    openingPage: number | null;
}

// Serialized-size approximations of one entry's fixed fields, used so the history
// budget can be charged without stringifying whole snapshots on every edit.
const BOOKMARK_ENTRY_FIXED_BYTES = 120;
const PAGE_LABEL_RANGE_FIXED_BYTES = 64;

function estimateBookmarkBytes(entries: readonly IPdfBookmarkEntry[]): number {
    let total = 0;
    for (const entry of entries) {
        total += BOOKMARK_ENTRY_FIXED_BYTES + entry.title.length + estimateBookmarkBytes(entry.items);
    }
    return total;
}

function estimateSnapshotBytes(snapshot: IWorkspaceMetadataSnapshot) {
    let total = estimateBookmarkBytes(snapshot.bookmarkItems);
    for (const range of snapshot.pageLabelRanges) {
        total += PAGE_LABEL_RANGE_FIXED_BYTES + range.prefix.length;
    }
    return total;
}

export const useWorkspaceMetadataHistory = (deps: {
    bookmarkItems: Ref<IPdfBookmarkEntry[]>;
    /** The bookmark owner's undo/redo command: puts recorded items back and advances the outline revision. */
    restoreBookmarks?: (bookmarks: IPdfBookmarkEntry[]) => void;
    bookmarksDirty: Ref<boolean>;
    pageLabelRanges: Readonly<Ref<IPdfPageLabelRange[]>>;
    /** The label owner's undo/redo command: puts recorded ranges back. */
    restorePageLabelRanges: (ranges: IPdfPageLabelRange[]) => void;
    pageLabelsDirty: Ref<boolean>;
    openingPage?: Readonly<Ref<number | null>>;
    restoreOpeningPage?: (page: number | null) => void;
    openingPageDirty?: Ref<boolean>;
    commandSink: IWorkspaceCommandSink;
}) => {
    const currentSnapshot = shallowRef<IWorkspaceMetadataSnapshot | null>(null);
    const cleanSnapshot = shallowRef<IWorkspaceMetadataSnapshot | null>(null);
    const isApplyingSnapshot = ref(false);

    function captureCurrentSnapshot(): IWorkspaceMetadataSnapshot {
        return structuredClone({
            bookmarkItems: toRaw(deps.bookmarkItems.value),
            pageLabelRanges: toRaw(deps.pageLabelRanges.value),
            openingPage: deps.openingPage?.value ?? null,
        });
    }

    function captureCleanState() {
        const baseline = cleanSnapshot.value;
        return (field?: keyof IWorkspaceMetadataSnapshot) => {
            cleanSnapshot.value = baseline;
            // A catalog read reconciles its own field; file history restores both.
            if (field) {
                markCurrentStateClean(field, baseline?.[field]);
            } else {
                syncDirtyFlags(currentSnapshot.value ?? captureCurrentSnapshot());
            }
        };
    }

    function syncDirtyFlags(snapshot: IWorkspaceMetadataSnapshot) {
        const baseline = cleanSnapshot.value;
        deps.bookmarksDirty.value = baseline !== null && !isEqual(snapshot.bookmarkItems, baseline.bookmarkItems);
        deps.pageLabelsDirty.value = baseline !== null && !isEqual(snapshot.pageLabelRanges, baseline.pageLabelRanges);
        if (deps.openingPageDirty) {
            deps.openingPageDirty.value = baseline !== null && snapshot.openingPage !== baseline.openingPage;
        }
    }

    function applySnapshot(snapshot: IWorkspaceMetadataSnapshot, previous: IWorkspaceMetadataSnapshot) {
        isApplyingSnapshot.value = true;
        try {
            if (!isEqual(snapshot.bookmarkItems, previous.bookmarkItems)) {
                const restored = structuredClone(snapshot.bookmarkItems);
                if (deps.restoreBookmarks) {
                    deps.restoreBookmarks(restored);
                } else {
                    deps.bookmarkItems.value = restored;
                }
            }
            if (!isEqual(snapshot.pageLabelRanges, previous.pageLabelRanges)) {
                deps.restorePageLabelRanges(structuredClone(snapshot.pageLabelRanges));
            }
            if (snapshot.openingPage !== previous.openingPage) {
                deps.restoreOpeningPage?.(snapshot.openingPage);
            }
            const current = captureCurrentSnapshot();
            currentSnapshot.value = current;
            syncDirtyFlags(current);
        } finally {
            isApplyingSnapshot.value = false;
        }
    }

    function resetHistoryToCurrentState() {
        const snapshot = captureCurrentSnapshot();
        deps.commandSink.reset('metadata');
        currentSnapshot.value = snapshot;
        return snapshot;
    }

    function resetToCurrentState() {
        const snapshot = resetHistoryToCurrentState();
        cleanSnapshot.value = snapshot;
        syncDirtyFlags(snapshot);
    }

    function restoreCurrentState(restore: () => void) {
        isApplyingSnapshot.value = true;
        try {
            restore();
        } finally {
            isApplyingSnapshot.value = false;
        }
        const snapshot = resetHistoryToCurrentState();
        syncDirtyFlags(snapshot);
    }

    // `written` is the field's value as a save put it on disk; the field is
    // then clean only where the current value still equals it.
    function markCurrentStateClean<TField extends keyof IWorkspaceMetadataSnapshot>(
        field?: TField,
        written?: IWorkspaceMetadataSnapshot[TField],
    ) {
        const snapshot = captureCurrentSnapshot();
        if (field === undefined) {
            cleanSnapshot.value = snapshot;
            currentSnapshot.value = snapshot;
            syncDirtyFlags(snapshot);
            return;
        }
        const clean = written === undefined ? snapshot[field] : structuredClone(written);
        cleanSnapshot.value = cleanSnapshot.value
            ? {
                  ...cleanSnapshot.value,
                  [field]: clean,
              }
            : snapshot;
        currentSnapshot.value = snapshot;
        // A field read clears only its own flag. The other field may be
        // between a reload's clear and its own read, which is no edit.
        const dirty = !isEqual(snapshot[field], clean);
        if (field === 'bookmarkItems') {
            deps.bookmarksDirty.value = dirty;
        } else if (field === 'pageLabelRanges') {
            deps.pageLabelsDirty.value = dirty;
        } else if (field === 'openingPage') {
            if (deps.openingPageDirty) {
                deps.openingPageDirty.value = dirty;
            }
        } else {
            assertNever(field);
        }
    }

    function recordCurrentState() {
        if (isApplyingSnapshot.value) {
            return;
        }

        const snapshot = captureCurrentSnapshot();
        const current = currentSnapshot.value;
        if (!current) {
            currentSnapshot.value = snapshot;
            cleanSnapshot.value ??= snapshot;
            syncDirtyFlags(snapshot);
            return;
        }

        if (isEqual(snapshot, current)) {
            syncDirtyFlags(snapshot);
            return;
        }

        // The shared command owns both immutable inverse payloads. Dropping it
        // releases them; the metadata owner retains only the current/clean state.
        let before: IWorkspaceMetadataSnapshot | null = current;
        let after: IWorkspaceMetadataSnapshot | null = snapshot;
        currentSnapshot.value = snapshot;
        deps.commandSink.register({
            source: 'metadata',
            undo: () => {
                if (!before || !after) {
                    return false;
                }
                applySnapshot(before, after);
                return true;
            },
            cmd: () => {
                if (!after || !before) {
                    return false;
                }
                applySnapshot(after, before);
                return true;
            },
            estimatedBytes: estimateSnapshotBytes(snapshot) + estimateSnapshotBytes(current),
            onDiscard: () => {
                before = null;
                after = null;
            },
        });
        syncDirtyFlags(snapshot);
    }

    return {
        captureCleanState,
        resetToCurrentState,
        restoreCurrentState,
        markCurrentStateClean,
        recordCurrentState,
    };
};
