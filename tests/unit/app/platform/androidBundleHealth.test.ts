import { beforeEach, expect, it, vi } from 'vitest';
import { markBundleHealthy } from '@app/platform/androidPlatformApi';

const { acknowledge, run } = vi.hoisted(() => ({ acknowledge: vi.fn(), run: vi.fn() }));
vi.mock('@app/platform/android/bridge', () => ({ evbShell: { markBundleHealthy: acknowledge } }));
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: run }));

beforeEach(() => {
    vi.clearAllMocks();
});

it('only acknowledges a clean page count through the production worker command', async () => {
    run.mockResolvedValueOnce({ report: { pageCount: 1, warnings: [] } });
    await markBundleHealthy();
    expect(run).toHaveBeenCalledWith({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [expect.any(Blob)], {
        signal: expect.any(AbortSignal),
    });
    expect(acknowledge).toHaveBeenCalledOnce();
});

it.each([
    { pageCount: 1, warnings: ['damaged'] },
    { pageCount: 0, warnings: [] },
    { pageCount: 2, warnings: [] },
])('does not accept a warning or incorrect page count: %o', async (reply) => {
    run.mockResolvedValueOnce({ report: reply });
    await expect(markBundleHealthy()).rejects.toThrow(/document engine/u);
    expect(acknowledge).not.toHaveBeenCalled();
});

it('keeps the boot unconfirmed when the worker cannot fetch its module', async () => {
    run.mockRejectedValueOnce(new Error('Worker fetch failed'));
    await expect(markBundleHealthy()).rejects.toThrow('Worker fetch failed');
    expect(acknowledge).not.toHaveBeenCalled();
});

it('leaves a queued probe unconfirmed at the boot deadline', async () => {
    const controller = new AbortController();
    const deadline = vi.spyOn(AbortSignal, 'timeout').mockReturnValue(controller.signal);
    try {
        const queued = Promise.withResolvers<void>();
        run.mockImplementationOnce(() => {
            queued.resolve();
            return new Promise(() => {});
        });
        const boot = markBundleHealthy();
        await queued.promise;
        controller.abort(new DOMException('Deadline expired', 'TimeoutError'));
        await expect(boot).rejects.toMatchObject({ name: 'TimeoutError' });
        expect(acknowledge).not.toHaveBeenCalled();
    } finally {
        deadline.mockRestore();
    }
});
