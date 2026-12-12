import { describe, expect, it, vi } from 'vitest';
import { useBookmarkState } from '@app/modules/pdf-viewer/runtime/composables/pdf/useBookmarkState';

describe('useBookmarkState', () => {
    it.each([{ items: [] }])('preserves an unsaved bookmark replacement, including deletion, through recovery', ({ items }) => {
        const source = useBookmarkState({ markDirty: vi.fn() });
        source.handleBookmarksChange({
            bookmarks: items,
            dirty: true,
        });
        const recovery = source.captureRecovery();
        expect(recovery).toBeDefined();
        const restored = useBookmarkState({ markDirty: vi.fn() });
        restored.restoreRecovery(recovery!);
        expect(restored.bookmarkItems.value).toEqual(items);
        expect(restored.bookmarksDirty.value).toBe(true);
        expect(restored.bookmarksResolved.value).toBe(true);
        restored.markBookmarksSaved();
        expect(restored.captureRecovery()).toBeUndefined();
    });
});
