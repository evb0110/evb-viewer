import { describe, expect, it, vi } from 'vitest';
import { createStagedRasterWindow } from '@evb/scan-cleanup/core/createStagedRasterWindow';
import { mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

function createRecordingWindow(
    pages: readonly number[],
    window: number,
    overrides: { stage?: (pageNumber: number) => Promise<void> } = {},
) {
    const resident = new Set<number>();
    const staged: number[] = [];
    const unstaged: number[] = [];
    let peak = 0;
    const controller = createStagedRasterWindow({
        pages,
        window,
        async stage(pageNumber) {
            await overrides.stage?.(pageNumber);
            resident.add(pageNumber);
            staged.push(pageNumber);
            peak = Math.max(peak, resident.size);
        },
        async unstage(pageNumber) {
            resident.delete(pageNumber);
            unstaged.push(pageNumber);
        },
        async isStaged(pageNumber) {
            return resident.has(pageNumber);
        },
    });
    return {
        controller,
        resident,
        staged,
        unstaged,
        peak: () => peak,
    };
}

describe('createStagedRasterWindow', () => {
    it('keeps physical raster occupancy bounded when unlink is refused', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-eviction-regression-'));
        let refuseUnlink = true;
        let peakFiles = 0;
        const controller = createStagedRasterWindow({
            pages: [1, 2, 3, 4, 5],
            window: 1,
            stage: async (pageNumber) => {
                await writeFile(join(root, `${pageNumber}.ppm`), `raster-${pageNumber}`);
                peakFiles = Math.max(peakFiles, (await readdir(root)).length);
            },
            unstage: async (pageNumber) => {
                if (refuseUnlink) {
                    throw Object.assign(new Error('raster unlink denied'), { code: 'EACCES' });
                }
                await rm(join(root, `${pageNumber}.ppm`));
            },
            isStaged: async (pageNumber) => (await readdir(root)).includes(`${pageNumber}.ppm`),
        });
        try {
            for (const pageNumber of [1, 2, 3, 4, 5]) {
                try {
                    await controller.acquire(pageNumber);
                } catch (error) {
                    // Failing admission with the filesystem cause is valid;
                    // admitting another raster over the physical bound is not.
                    expect(error).toMatchObject({ message: expect.stringContaining('unlink denied') });
                    break;
                }
                expect(await readFile(join(root, `${pageNumber}.ppm`), 'utf8')).toBe(`raster-${pageNumber}`);
                controller.release(pageNumber);
            }
            expect(peakFiles).toBeLessThanOrEqual(1);
        } finally {
            refuseUnlink = false;
            await controller.dispose();
            await rm(root, {
                recursive: true,
                force: true,
            });
        }
    });

    it('keeps at most one window of rasters on disk across a long document', async () => {
        const pages = Array.from({ length: 148 }, (_, index) => index + 1);
        const harness = createRecordingWindow(pages, 3);
        await harness.controller.prime();
        for (const pageNumber of pages) {
            await harness.controller.acquire(pageNumber);
            expect(harness.resident.has(pageNumber)).toBe(true);
            expect(harness.resident.size).toBeLessThanOrEqual(3);
            harness.controller.release(pageNumber);
        }
        await harness.controller.dispose();

        expect(harness.peak()).toBeLessThanOrEqual(3);
        expect(harness.controller.peakResidentPages()).toBeLessThanOrEqual(3);
        // Every page was read, and the document never needed to exist at once.
        expect(new Set(harness.staged)).toEqual(new Set(pages));
        expect(harness.resident.size).toBe(0);
    });

    it('re-renders a released page instead of consuming it', async () => {
        const harness = createRecordingWindow([1, 2], 1);
        await harness.controller.acquire(1);
        harness.controller.release(1);
        await harness.controller.acquire(2);
        expect(harness.unstaged).toContain(1);
        harness.controller.release(2);
        // Reconciliation re-reads page 1 after the window already dropped it.
        await harness.controller.acquire(1);
        expect(harness.resident.has(1)).toBe(true);
        expect(harness.staged).toContain(1);
        await harness.controller.dispose();
    });

    it('drops every staged raster when the run is abandoned', async () => {
        const harness = createRecordingWindow([1, 2, 3], 3);
        await harness.controller.prime();
        await vi.waitFor(() => expect(harness.resident.size).toBe(3));
        await harness.controller.dispose();
        expect(harness.resident.size).toBe(0);
        expect(new Set(harness.unstaged)).toEqual(new Set([1, 2, 3]));
    });

    it('fails the lease that needed a slot whose raster could not be dropped, and drops it at disposal', async () => {
        // The filesystem refuses every drop until disposal begins.
        let disposing = false;
        const log = vi.fn();
        const resident = new Set<number>();
        const controller = createStagedRasterWindow({
            pages: [1, 2],
            window: 1,
            async stage(pageNumber) {
                resident.add(pageNumber);
            },
            async unstage(pageNumber) {
                if (!disposing) {
                    throw new Error(`unstage refused for page ${pageNumber}`);
                }
                resident.delete(pageNumber);
            },
            async isStaged(pageNumber) {
                return resident.has(pageNumber);
            },
            log,
        });
        await controller.acquire(1);
        controller.release(1);
        // A window of one: page 2 can only be admitted by dropping page 1, and
        // the filesystem refuses that drop. The window was admitted for one
        // raster's bytes, so staging page 2 beside it would exceed the disk
        // bound; the lease fails with the filesystem cause instead.
        await expect(controller.acquire(2)).rejects.toThrow('unstage refused for page 1');
        expect([...resident]).toEqual([1]);
        expect(controller.residentPages()).toEqual([1]);

        // The refused page stayed admitted, so disposal drops it again, and
        // this time the drop is accepted.
        disposing = true;
        await controller.dispose();
        expect(resident.size).toBe(0);
        expect(controller.residentPages()).toEqual([]);
    });

    it('stops read-ahead at a page it could not stage so that page can still be leased', async () => {
        const pages = Array.from({ length: 6 }, (_, index) => index + 1);
        let failPageThree = true;
        const harness = createRecordingWindow(pages, 2, {
            stage: async (pageNumber) => {
                if (pageNumber === 3 && failPageThree) {
                    failPageThree = false;
                    throw new Error('render failed for page 3');
                }
            },
        });
        await harness.controller.prime();
        // One sequential reader that lets read-ahead settle between pages, as
        // the sidecar does while it analyses one: nothing else will release a
        // slot while page 3 waits, so read-ahead past the failed page would
        // strand it. Staging here is microtask-only, so one turn settles it.
        for (const pageNumber of pages) {
            await harness.controller.acquire(pageNumber);
            expect(harness.resident.has(pageNumber)).toBe(true);
            harness.controller.release(pageNumber);
            await new Promise(setImmediate);
        }
        expect(harness.peak()).toBeLessThanOrEqual(2);
        await harness.controller.dispose();
        expect(harness.resident.size).toBe(0);
    });

    it('surfaces an on-demand staging failure and swallows a prefetch failure', async () => {
        const failures = new Set([2, 3]);
        const log = vi.fn();
        const resident = new Set<number>();
        const controller = createStagedRasterWindow({
            pages: [1, 2, 3],
            window: 2,
            async stage(pageNumber) {
                if (failures.has(pageNumber)) {
                    throw new Error(`render failed for page ${pageNumber}`);
                }
                resident.add(pageNumber);
            },
            async unstage(pageNumber) {
                resident.delete(pageNumber);
            },
            async isStaged(pageNumber) {
                return resident.has(pageNumber);
            },
            log,
        });
        await controller.acquire(1);
        // Releasing prefetches page 2, whose failure must not fail the run.
        controller.release(1);
        await vi.waitFor(() => {
            expect(log.mock.calls.some(([level, message]) => level === 'debug' && message.includes('page 2'))).toBe(true);
        });

        await expect(controller.acquire(2)).rejects.toThrow('render failed for page 2');
        // A failed stage leaves no slot behind: the next page can still be
        // admitted once its own render succeeds.
        failures.delete(3);
        await controller.acquire(3);
        expect(resident.has(3)).toBe(true);
        await controller.dispose();
        expect(resident.size).toBe(0);
    });
});
