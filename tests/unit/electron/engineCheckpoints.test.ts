import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Job } from '@contracts/engine.generated';
import { withResumableEngineScratch } from '@electron/utils/engineCheckpoints';
import { ENGINE_CHECKPOINTS_DIR_NAME, sweepStaleManagedScratchTempDirs } from '@electron/utils/managedScratchTemp';

describe('desktop persistent engine checkpoints (D1 / R02-4 / R05-2)', () => {
    let root: string;
    let inputA: string;
    let inputB: string;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-engine-checkpoints-'));
        inputA = join(root, 'book-a.pdf');
        inputB = join(root, 'book-b.pdf');
        await writeFile(inputA, '%PDF-1.7\nbook-a-bytes\n%%EOF\n');
        await writeFile(inputB, '%PDF-1.7\nbook-b-bytes\n%%EOF\n');
    });

    afterEach(async () => {
        await rm(root, { recursive: true, force: true });
    });

    const djvuJob: Job = {
        kind: 'djvu-to-pdf',
        options: { pageNumbers: [1, 2, 3], pdfStrategy: 'direct' },
    };

    it('reuses the same persistent scratch across an interruption and discards retired checkpoints on completion', async () => {
        let firstScratch = '';
        await expect(
            withResumableEngineScratch(
                djvuJob,
                [inputA],
                async (scratch) => {
                    firstScratch = scratch;
                    await writeFile(join(scratch, 'djvu-Direct-1'), 'page-1-checkpoint');
                    throw new Error('interrupted mid-job');
                },
                { baseDir: root },
            ),
        ).rejects.toThrow('interrupted mid-job');

        expect(firstScratch).toContain(ENGINE_CHECKPOINTS_DIR_NAME);
        expect(existsSync(join(firstScratch, 'djvu-Direct-1'))).toBe(true);

        let restoredContent = '';
        await withResumableEngineScratch(
            djvuJob,
            [inputA],
            async (scratch) => {
                expect(scratch).toBe(firstScratch);
                restoredContent = await readFile(join(scratch, 'djvu-Direct-1'), 'utf8');
                return 'ok';
            },
            { baseDir: root },
        );

        expect(restoredContent).toBe('page-1-checkpoint');
        expect(existsSync(firstScratch)).toBe(false);
    });

    it('isolates changed inputs and changed options into distinct checkpoint slots', async () => {
        let slotA = '';
        let slotB = '';
        let slotOpt = '';

        await expect(
            withResumableEngineScratch(
                djvuJob,
                [inputA],
                async (scratch) => {
                    slotA = scratch;
                    throw new Error('stop');
                },
                { baseDir: root },
            ),
        ).rejects.toThrow('stop');

        await expect(
            withResumableEngineScratch(
                djvuJob,
                [inputB],
                async (scratch) => {
                    slotB = scratch;
                    throw new Error('stop');
                },
                { baseDir: root },
            ),
        ).rejects.toThrow('stop');

        await expect(
            withResumableEngineScratch(
                { kind: 'djvu-to-pdf', options: { pageNumbers: [1, 2, 3], pdfStrategy: 'compact-djvu-aware' } },
                [inputA],
                async (scratch) => {
                    slotOpt = scratch;
                    throw new Error('stop');
                },
                { baseDir: root },
            ),
        ).rejects.toThrow('stop');

        expect(new Set([slotA, slotB, slotOpt]).size).toBe(3);
    });

    it('excludes concurrent writers of the same identity by routing the second to an isolated disposable scope', async () => {
        const entered = Promise.withResolvers<void>();
        const release = Promise.withResolvers<void>();
        let ownerScratch = '';
        let concurrentScratch = '';

        const first = withResumableEngineScratch(
            djvuJob,
            [inputA],
            async (scratch) => {
                ownerScratch = scratch;
                entered.resolve();
                await release.promise;
                return 'first';
            },
            { baseDir: root },
        );

        await entered.promise;
        const second = await withResumableEngineScratch(
            djvuJob,
            [inputA],
            async (scratch) => {
                concurrentScratch = scratch;
                return 'second';
            },
            { baseDir: root },
        );

        release.resolve();
        expect(await first).toBe('first');
        expect(second).toBe('second');
        expect(concurrentScratch).not.toBe(ownerScratch);
        expect(existsSync(concurrentScratch)).toBe(false);
        expect(existsSync(ownerScratch)).toBe(false);
    });

    it('sweeps expired checkpoints while keeping active slots', async () => {
        let staleSlot = '';
        await expect(
            withResumableEngineScratch(
                djvuJob,
                [inputA],
                async (scratch) => {
                    staleSlot = scratch;
                    await writeFile(join(scratch, 'page-1'), 'checkpoint');
                    throw new Error('aborted');
                },
                { baseDir: root },
            ),
        ).rejects.toThrow('aborted');

        const oldDate = new Date(Date.now() - 48 * 60 * 60 * 1000);
        await utimes(staleSlot, oldDate, oldDate);

        const activeEntered = Promise.withResolvers<void>();
        const activeRelease = Promise.withResolvers<void>();
        let liveSlot = '';
        const liveRun = withResumableEngineScratch(
            djvuJob,
            [inputB],
            async (scratch) => {
                liveSlot = scratch;
                await utimes(scratch, oldDate, oldDate);
                activeEntered.resolve();
                await activeRelease.promise;
            },
            { baseDir: root },
        );

        await activeEntered.promise;
        const deleted = await sweepStaleManagedScratchTempDirs(root, 24 * 60 * 60 * 1000);
        expect(deleted).toBe(1);
        expect(existsSync(staleSlot)).toBe(false);
        expect(existsSync(liveSlot)).toBe(true);

        activeRelease.resolve();
        await liveRun;
        expect(existsSync(liveSlot)).toBe(false);
    });

    it('wires convertDjvuPagesToPdf to pass stable resumable scratch separate from outputPath', async () => {
        const runDesktopEngine = vi.fn().mockImplementation(async (_job, _inputs, opts: { outputPath?: string; scratch?: string }) => {
            return {
                output: opts.outputPath ?? null,
                report: { pageCount: 2, strategy: 'direct', sourceTextNotPreserved: false },
            };
        });
        vi.resetModules();
        vi.doMock('@electron/engine', () => ({ runDesktopEngine }));
        vi.doMock('@electron/features/djvu/main/metadata', () => ({
            getDjvuIndirectComponents: async () => [],
        }));
        vi.doMock('@electron/utils/appTempDir', () => ({ getAppTempDir: () => root }));
        try {
            const { convertDjvuPagesToPdf } = await import('@electron/features/djvu/main/convertDjvuPagesToPdf');
            const outputPath = join(root, 'out.pdf');
            await convertDjvuPagesToPdf(inputA, outputPath, { pageNumbers: [1, 2] }, new AbortController().signal);
            const passed = runDesktopEngine.mock.calls[0]?.[2] as { scratch?: string; outputPath?: string };
            expect(passed.scratch).toContain(ENGINE_CHECKPOINTS_DIR_NAME);
            expect(passed.outputPath).toBe(outputPath);
            expect(passed.outputPath?.startsWith(passed.scratch!)).toBe(false);
        } finally {
            vi.doUnmock('@electron/engine');
            vi.doUnmock('@electron/features/djvu/main/metadata');
            vi.doUnmock('@electron/utils/appTempDir');
            vi.resetModules();
        }
    });
});
