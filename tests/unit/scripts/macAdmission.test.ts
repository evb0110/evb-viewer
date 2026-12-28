import { describe, expect, it, vi } from 'vitest';
import { admitMac } from '@scripts/ci/mac-admission.mjs';

const release = { workflow_runs: [{ id: 42, run_attempt: 2, display_title: 'Release v1.2.3' }] };
const app = { name: 'Build Stable Mac app', status: 'in_progress', runner_id: 2 };
const engine = { ...app, name: 'Build Stable Mac engine' };

describe('Mac admission', () => {
    it.each([[], [{ display_title: 'Nightly v1.2.3' }]])('returns immediately without a Stable dispatch', async (...runs) => {
        const get = vi.fn().mockResolvedValue({ workflow_runs: runs });
        const wait = vi.fn();
        await admitMac(get, wait);
        expect(get).toHaveBeenCalledTimes(1);
        expect(wait).not.toHaveBeenCalled();
    });

    it('waits for both runners in the current attempt, even if the first has finished', async () => {
        const get = vi
            .fn()
            .mockResolvedValueOnce(release)
            .mockResolvedValueOnce({ jobs: [{ name: 'gate', status: 'in_progress' }] })
            .mockResolvedValueOnce({ jobs: [app, { ...engine, status: 'queued', runner_id: 0 }] })
            .mockResolvedValueOnce({ jobs: [{ ...app, status: 'completed' }, engine] });
        const wait = vi.fn();
        await admitMac(get, wait);
        expect(get).toHaveBeenLastCalledWith('runs/42/attempts/2/jobs?per_page=100', expect.any(AbortSignal));
        expect(wait).toHaveBeenCalledTimes(2);
    });

    it('proceeds on API failure or the thirty minute deadline', async () => {
        const timeout = vi.spyOn(AbortSignal, 'timeout').mockReturnValue(AbortSignal.abort());
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
            await admitMac(
                vi
                    .fn()
                    .mockResolvedValueOnce(release)
                    .mockResolvedValueOnce({ jobs: [app] }),
            );
            expect(timeout).toHaveBeenCalledWith(1_800_000);
            expect(warn).toHaveBeenCalledWith(expect.stringContaining('30 minutes'));
            timeout.mockRestore();
            await admitMac(vi.fn().mockRejectedValue(new Error('API down')));
            expect(warn).toHaveBeenCalledWith(expect.stringContaining('API down'));
        } finally {
            timeout.mockRestore();
            warn.mockRestore();
        }
    });
});
