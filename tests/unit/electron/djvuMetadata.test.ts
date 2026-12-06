import {beforeEach, describe, expect, it, vi} from 'vitest';

const mocks = vi.hoisted(() => ({runDjvuEngine: vi.fn()}));

vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({runDjvuEngine: mocks.runDjvuEngine}));
vi.mock('@electron/utils/createLogger', () => ({createLogger: () => ({debug: vi.fn()})}));
vi.mock('@electron/features/djvu/main/getCachedDjvuHasText', () => ({getCachedDjvuHasText: vi.fn()}));

const {getDjvuPageCount, getDjvuOutlineBookmarks} = await import('@electron/features/djvu/main/metadata');

describe('DjVu metadata', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('distinguishes an empty source outline from failed outline extraction', async () => {
        mocks.runDjvuEngine.mockResolvedValueOnce({
            raw: [],
            pageComponents: {},
            pageCount: 2,
        });
        await expect(getDjvuOutlineBookmarks('/tmp/no-bookmarks.djvu')).resolves.toEqual([]);
        const failure = new Error('DjVu outline metadata exceeded 262144 bytes');
        mocks.runDjvuEngine.mockRejectedValueOnce(failure);
        await expect(getDjvuOutlineBookmarks('/tmp/failed-outline.djvu')).rejects.toBe(failure);
    });

    it('rejects page counts outside the JavaScript safe-integer range', async () => {
        mocks.runDjvuEngine.mockResolvedValue({
            pageCount: 9_007_199_254_740_992,
            sourceDpi: 300,
            isIndirect: false,
            files: [],
        });

        await expect(getDjvuPageCount('/tmp/unsafe.djvu')).rejects.toThrow('Invalid DjVu page count');
    });
});
