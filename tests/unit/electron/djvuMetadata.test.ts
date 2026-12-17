import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    runDesktopEngine: vi.fn(),
    getCachedDjvuHasText: vi.fn(),
}));

vi.mock('@electron/engine', () => ({ runDesktopEngine: mocks.runDesktopEngine }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => ({ debug: vi.fn() }) }));
vi.mock('@electron/features/djvu/main/getCachedDjvuHasText', () => ({ getCachedDjvuHasText: mocks.getCachedDjvuHasText }));

const { getDjvuHasText, getDjvuPageCount, getDjvuOutlineBookmarks } = await import('@electron/features/djvu/main/metadata');

describe('DjVu metadata', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('distinguishes an empty source outline from failed outline extraction', async () => {
        mocks.runDesktopEngine.mockResolvedValueOnce({
            output: null,
            report: {
                op: 'outline',
                value: {
                    raw: [],
                    pageComponents: {},
                    pageCount: 2,
                },
            },
        });
        await expect(getDjvuOutlineBookmarks('/tmp/no-bookmarks.djvu')).resolves.toEqual([]);
        const failure = new Error('DjVu outline metadata exceeded 262144 bytes');
        mocks.runDesktopEngine.mockRejectedValueOnce(failure);
        await expect(getDjvuOutlineBookmarks('/tmp/failed-outline.djvu')).rejects.toBe(failure);
    });

    it('rejects page counts outside the JavaScript safe-integer range', async () => {
        mocks.runDesktopEngine.mockResolvedValue({
            output: null,
            report: {
                op: 'doc-info',
                value: {
                    pageCount: 9_007_199_254_740_992,
                    sourceDpi: 300,
                    docType: 'single',
                    hasOutline: false,
                    files: [],
                },
            },
        });

        await expect(getDjvuPageCount('/tmp/unsafe.djvu')).rejects.toThrow('Invalid DjVu page count');
    });

    it('delegates hasText to getCachedDjvuHasText and propagates abort errors', async () => {
        const controller = new AbortController();
        mocks.getCachedDjvuHasText.mockResolvedValueOnce(true);
        await expect(getDjvuHasText('/tmp/sample.djvu', { signal: controller.signal })).resolves.toBe(true);
        expect(mocks.getCachedDjvuHasText).toHaveBeenCalledWith('/tmp/sample.djvu', controller.signal);

        const abortError = new DOMException('Canceled', 'AbortError');
        mocks.getCachedDjvuHasText.mockRejectedValueOnce(abortError);
        await expect(getDjvuHasText('/tmp/sample.djvu', { signal: controller.signal })).rejects.toBe(abortError);
    });
});
