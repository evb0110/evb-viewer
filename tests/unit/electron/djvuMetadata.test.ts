import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    runDjvuEngine: vi.fn(),
    getCachedDjvuHasText: vi.fn(),
}));

vi.mock('@electron/features/djvu/main/djvuEnginePool', () => ({ runDjvuEngine: mocks.runDjvuEngine }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => ({ debug: vi.fn() }) }));
vi.mock('@electron/features/djvu/main/getCachedDjvuHasText', () => ({ getCachedDjvuHasText: mocks.getCachedDjvuHasText }));

const { JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS, JobBrokerLowMemoryAdmissionError } = await import('@electron/resources/jobBroker');
const { getDjvuHasText, getDjvuPageCount, getDjvuOutlineBookmarks } = await import('@electron/features/djvu/main/metadata');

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

    it('passes the bounded low-memory admission deadline to getCachedDjvuHasText and propagates low-memory errors', async () => {
        mocks.getCachedDjvuHasText.mockResolvedValueOnce(true);
        await expect(getDjvuHasText('/tmp/sample.djvu')).resolves.toBe(true);
        expect(mocks.getCachedDjvuHasText).toHaveBeenCalledWith('/tmp/sample.djvu', undefined, undefined, {
            memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
        });

        const lowMemError = new JobBrokerLowMemoryAdmissionError({
            kind: 'djvu-engine',
            timeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
            requiredBytes: 128 * 1024 * 1024,
            availableBytes: 64 * 1024 * 1024,
        });
        mocks.getCachedDjvuHasText.mockRejectedValueOnce(lowMemError);
        await expect(getDjvuHasText('/tmp/sample.djvu')).rejects.toBe(lowMemError);
    });
});
