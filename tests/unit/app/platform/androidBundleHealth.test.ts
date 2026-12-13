import { beforeEach, expect, it, vi } from 'vitest';
import { markBundleHealthy } from '@app/platform/androidPlatformApi';

const { acknowledge, run } = vi.hoisted(() => ({ acknowledge: vi.fn(), run: vi.fn() }));
vi.mock('@app/platform/android/bridge', () => ({ evbShell: { markBundleHealthy: acknowledge } }));
vi.mock('@app/platform/browser-api/browserQpdfEngineClient', () => ({ runBrowserQpdfCommand: run }));

beforeEach(() => {
    vi.clearAllMocks();
});

it('only acknowledges a clean page count through the production worker command', async () => {
    run.mockResolvedValueOnce({ exitCode: 0, stdout: '1\n' });
    await markBundleHealthy();
    expect(run).toHaveBeenCalledWith('page-count', expect.any(Uint8Array), { timeoutMs: 15_000 });
    expect(acknowledge).toHaveBeenCalledOnce();
});

it.each([
    { exitCode: 3, stdout: '1\n' },
    { exitCode: 0, stdout: '0\n' },
    { exitCode: 0, stdout: 'unavailable' },
])('does not accept a warning or incorrect page count: %o', async (reply) => {
    run.mockResolvedValueOnce(reply);
    await expect(markBundleHealthy()).rejects.toThrow(/qpdf/u);
    expect(acknowledge).not.toHaveBeenCalled();
});

it('keeps the boot unconfirmed when the worker cannot fetch its module', async () => {
    run.mockRejectedValueOnce(new Error('Worker fetch failed'));
    await expect(markBundleHealthy()).rejects.toThrow('Worker fetch failed');
    expect(acknowledge).not.toHaveBeenCalled();
});
