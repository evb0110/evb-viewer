import type * as TAtomicReplace from '@electron/utils/atomicReplace';
import type * as TManagedScratch from '@electron/utils/managedScratchTemp';

import { basename, join } from 'path';
import { existsSync, readdirSync } from 'fs';
import { chmod, copyFile, mkdtemp, mkdir, readFile, readdir, rm, symlink, writeFile } from 'fs/promises';
import type * as FsPromises from 'fs/promises';
import {
    createStopPoint,
    listStagedNames,
    refuseCompletionAppend,
    restartAfterCrash,
} from '@tests/unit/electron/helpers/crashedExportRestart';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
interface IManagedScratchDir {
    path: string;
    prefix: string;
}

const mocks = vi.hoisted(() => ({
    managedScratchDirs: [] as IManagedScratchDir[],
    stat: vi.fn(),
    rename: vi.fn(),
    // Test-only holds: a matching read or removal never settles, as if the process had stopped.
    holdRemoval: null as ((path: string) => boolean) | null,
    beforeAppend: null as ((path: string, data: string) => Promise<void>) | null,
    atomicReplace: vi.fn(),
    moveFileToMissingPath: vi.fn(),
    copyFileAtomic: vi.fn(),
    makeSiblingTempPath: vi.fn((targetPath: string) => `${targetPath}.tmp`),
    createManagedScratchTempDir: vi.fn(async (_prefix: string) => ''),
    pdfPageCount: 2,
}));
vi.mock('@electron/engine', () => ({
    async runDesktopEngine(_job: unknown, _inputs: unknown, { outputPath }: { outputPath: string }) {
        const files = Array.from({ length: mocks.pdfPageCount }, (_, index) => ({
            offset: index,
            length: 1,
            suffix: mocks.pdfPageCount === 1 ? '' : `-${String(index + 1).padStart(3, '0')}`,
        }));
        await writeFile(
            outputPath,
            Uint8Array.from(files, (_, i) => i + 1),
        );
        return { output: outputPath, report: { files } };
    },
}));
vi.mock('fs/promises', async () => {
    const actual = await vi.importActual<typeof FsPromises>('fs/promises');
    return {
        ...actual,
        appendFile: async (
            path: Parameters<typeof actual.appendFile>[0],
            data: string,
            options?: Parameters<typeof actual.appendFile>[2],
        ) => {
            await mocks.beforeAppend?.(String(path), data);
            return actual.appendFile(path, data, options);
        },
        rename: mocks.rename,
        rm: async (path: Parameters<typeof actual.rm>[0], options?: Parameters<typeof actual.rm>[1]) => {
            if (mocks.holdRemoval?.(String(path))) {
                return new Promise<void>(() => undefined);
            }
            return actual.rm(path, options);
        },
        stat: mocks.stat,
    };
});

// A flush matters only across a power cut, which no unit test can make. On a
// busy disk each one waits for the disk's whole journal, seconds at a time.
vi.mock('@electron/utils/fsyncPath', () => ({
    fsyncDirectory: async () => undefined,
    fsyncDirectorySync: () => undefined,
    fsyncFile: async () => undefined,
    fsyncFileSync: () => undefined,
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

vi.mock('@electron/utils/atomicReplace', () => ({
    atomicReplace: (...args: unknown[]) => mocks.atomicReplace(...args),
    makeSiblingTempPath: (...args: [string]) => mocks.makeSiblingTempPath(...args),
    moveFileToMissingPath: (...args: [string, string]) => mocks.moveFileToMissingPath(...args),
}));
vi.mock('@electron/utils/managedScratchTemp', async (importOriginal) => ({
    ...(await importOriginal<typeof TManagedScratch>()),
    createManagedScratchTempDir: (...args: [string]) => mocks.createManagedScratchTempDir(...args),
    usingManagedScratchScope: async (prefix: string, _rootPath: string, run: (scratchPath: string) => Promise<unknown>) => {
        const path = await mocks.createManagedScratchTempDir(prefix);
        try {
            return await run(path);
        } finally {
            await rm(path, { force: true, recursive: true });
        }
    },
}));
vi.mock('@electron/file-access/documentFileWriteAtomic', () => ({ copyFileAtomic: mocks.copyFileAtomic }));

const {
    commitStagedFilePublications,
    exportPdfPagesAsImages,
    promoteStagedFiles,
    createStagedFilePublicationLedger,
    rollbackStagedFilePublications,
} = await import('@electron/features/image-export/main/export');
const { buildOutputPathWithSuffix } = await import('@electron/utils/boundedPathComponent');
const { resolveSuffixedOutputPathConflicts } = await import('@electron/features/image-export/main/imageExportPathPlanning');
const realFs = await vi.importActual<typeof FsPromises>('fs/promises');
const realAtomicReplace = await vi.importActual<typeof TAtomicReplace>('@electron/utils/atomicReplace');
const realManagedScratch = await vi.importActual<typeof TManagedScratch>('@electron/utils/managedScratchTemp');
const RESTORED_ON_NEXT_START =
    'EVB Viewer could not finish checking the files of an unfinished export. Make sure their folder can be reached, then restart EVB Viewer. Until then, keep any copies it left beside your files.';

// What an incomplete rollback tells a person about the files the export replaced.
function readRollbackOutcome(failure: unknown) {
    const errors = failure instanceof AggregateError ? failure.errors : [];
    return errors.find((error): error is Error => error instanceof Error && error.name === 'ImageExportRollbackError')?.message;
}

describe('image export', () => {
    let tempDir = '';

    beforeEach(async () => {
        await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
        tempDir = await mkdtemp(join(process.cwd(), '.devkit', 'image-export-test-'));
        mocks.stat.mockReset();
        mocks.rename.mockReset();
        mocks.holdRemoval = null;
        mocks.beforeAppend = null;
        mocks.atomicReplace.mockReset();
        mocks.moveFileToMissingPath.mockReset();
        mocks.moveFileToMissingPath.mockImplementation(realAtomicReplace.moveFileToMissingPath);
        mocks.copyFileAtomic.mockReset();
        mocks.copyFileAtomic.mockImplementation(async (sourcePath: string, targetPath: string) => {
            await copyFile(sourcePath, targetPath);
        });
        mocks.makeSiblingTempPath.mockReset();
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        mocks.managedScratchDirs.length = 0;
        mocks.createManagedScratchTempDir.mockImplementation(async (prefix: string) => {
            const path = await realManagedScratch.createManagedScratchTempDir(prefix as TManagedScratch.TManagedScratchPrefix, tempDir);
            mocks.managedScratchDirs.push({
                path,
                prefix,
            });
            return path;
        });
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realFs.rename);
        mocks.pdfPageCount = 2;
    });

    afterEach(async () => {
        if (tempDir) {
            expect(mocks.managedScratchDirs.every(({ path }) => !existsSync(path))).toBe(true);
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('keeps long multi-page image export names distinct within the filesystem limit', async () => {
        const outputPath = join(tempDir, `${'long-export-name-'.repeat(20)}.png`);
        const firstOutputPath = join(tempDir, `${'long-export-name-'.repeat(20).slice(0, 247)}-001.png`);
        const secondOutputPath = join(tempDir, `${'long-export-name-'.repeat(20).slice(0, 247)}-002.png`);
        let stagedPathIndex = 0;
        mocks.makeSiblingTempPath.mockImplementation(() => join(tempDir, `.staged-image-${(stagedPathIndex += 1)}.tmp`));

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([firstOutputPath, secondOutputPath]);

        expect(Buffer.byteLength(basename(firstOutputPath), 'utf8')).toBeLessThanOrEqual(255);
        expect(Buffer.byteLength(basename(secondOutputPath), 'utf8')).toBeLessThanOrEqual(255);
        expect(firstOutputPath).not.toBe(secondOutputPath);
    });

    it('chooses non-conflicting derived image paths for multi-file exports', async () => {
        const outputPath = join(tempDir, 'exported.png');
        const firstExistingPath = join(tempDir, 'exported-001.png');
        const firstOutputPath = join(tempDir, 'exported-001-1.png');
        const secondOutputPath = join(tempDir, 'exported-002.png');
        await writeFile(firstExistingPath, 'existing-page');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([firstOutputPath, secondOutputPath]);

        expect(await readFile(firstExistingPath, 'utf8')).toBe('existing-page');
        expect(existsSync(firstOutputPath)).toBe(true);
        expect(existsSync(secondOutputPath)).toBe(true);
    });

    it.each([
        'a'.repeat(247),
        'a'.repeat(248),
        'a'.repeat(251),
        'a'.repeat(300),
        '文'.repeat(83),
        '😀'.repeat(63),
        `${'a'.repeat(245)}-001`,
    ])('preserves page and conflict suffixes across render chunks for %s', async (stem) => {
        mocks.pdfPageCount = 7;
        let stagedIndex = 0;
        mocks.makeSiblingTempPath.mockImplementation(() => join(tempDir, `.staged-${++stagedIndex}.tmp`));
        const template = join(tempDir, `${stem}.png`);
        const existingPaths = Array.from({ length: 7 }, (_, index) =>
            buildOutputPathWithSuffix(template, `-${String(index + 1).padStart(3, '0')}`),
        );
        await Promise.all(existingPaths.map((path) => writeFile(path, 'existing image')));
        const paths = await exportPdfPagesAsImages('/tmp/input.pdf', template);

        expect(new Set(paths).size).toBe(7);
        for (const [index, path] of paths.entries()) {
            expect(basename(path)).toMatch(new RegExp(`-${String(index + 1).padStart(3, '0')}-1\\.png$`, 'u'));
            expect(Buffer.byteLength(basename(path), 'utf8')).toBeLessThanOrEqual(255);
            expect([...(await readFile(path))]).toEqual([index + 1]);
        }
        for (const path of existingPaths) {
            expect(await readFile(path, 'utf8')).toBe('existing image');
        }
    });

    it('reserves duplicate planned targets and preserves page digits beyond 999', () => {
        const path = join(tempDir, `${'文'.repeat(100)}.png`);
        const paths = resolveSuffixedOutputPathConflicts([
            {
                path,
                suffix: '-999',
            },
            {
                path,
                suffix: '-999',
            },
            {
                path,
                suffix: '-1000',
            },
            {
                path,
                suffix: '-1000',
            },
        ]);
        expect(paths.map((target) => basename(target).match(/(-[\d-]+)\.png$/u)?.[1])).toEqual(['-999', '-999-1', '-1000', '-1000-1']);
        expect(new Set(paths).size).toBe(4);
        expect(paths.every((target) => Buffer.byteLength(basename(target), 'utf8') <= 255)).toBe(true);
        const tiffPaths = ['-part-001', '-part-002'].map((suffix) =>
            buildOutputPathWithSuffix(join(tempDir, `${'a'.repeat(300)}.tif`), suffix),
        );
        expect(tiffPaths.map((target) => basename(target).slice(-13))).toEqual(['-part-001.tif', '-part-002.tif']);
        expect(tiffPaths.every((target) => Buffer.byteLength(basename(target), 'utf8') === 255)).toBe(true);
    });

    it.each(['book', '界'.repeat(80)])(
        'preserves a rival appearing during installation and rolls back only its own suffixed files: %s',
        async (stem) => {
            const template = join(tempDir, `${stem}.png`);
            const target = buildOutputPathWithSuffix(template, '-001');
            const stagedPath = join(tempDir, '.job.tmp');
            const ledger = createStagedFilePublicationLedger();
            await writeFile(stagedPath, 'job bytes');
            let rivalCreated = false;
            mocks.moveFileToMissingPath.mockImplementation(async (source: string, destination: string) => {
                if (!rivalCreated) {
                    rivalCreated = true;
                    await writeFile(destination, 'rival bytes');
                }
                return realAtomicReplace.moveFileToMissingPath(source, destination);
            });
            const result = await promoteStagedFiles(
                [
                    {
                        stagedPath,
                        targetPath: template,
                        suffix: '-001',
                        allowOverwrite: false,
                    },
                ],
                undefined,
                ledger,
            );
            const actual = buildOutputPathWithSuffix(template, '-001-1');
            expect(result).toEqual([actual]);
            expect(Buffer.byteLength(basename(actual))).toBeLessThanOrEqual(255);
            expect(await readFile(target, 'utf8')).toBe('rival bytes');
            expect(await readFile(actual, 'utf8')).toBe('job bytes');
            await rollbackStagedFilePublications(ledger);
            expect(await readFile(target, 'utf8')).toBe('rival bytes');
            expect(existsSync(actual)).toBe(false);
            expect(listStagedNames(tempDir)).toEqual([]);
        },
    );

    it('rejects equivalent final targets before publishing any staged image', async () => {
        const targetPath = join(tempDir, 'duplicate.png');
        const firstStagedPath = join(tempDir, 'first.staged');
        const secondStagedPath = join(tempDir, 'second.staged');
        await writeFile(targetPath, 'original');
        await writeFile(firstStagedPath, 'page one');
        await writeFile(secondStagedPath, 'page two');

        await expect(
            promoteStagedFiles([
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath,
                },
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: `${tempDir}/./duplicate.png`,
                },
            ]),
        ).rejects.toThrow('Duplicate image export target');

        expect(mocks.atomicReplace).not.toHaveBeenCalled();
        expect(await readFile(targetPath, 'utf8')).toBe('original');
        expect(existsSync(firstStagedPath)).toBe(false);
        expect(existsSync(secondStagedPath)).toBe(false);
    });

    it('keeps an existing image target when atomic replacement fails', async () => {
        mocks.pdfPageCount = 1;
        mocks.atomicReplace.mockRejectedValue(new Error('replace failed'));

        const outputPath = join(tempDir, 'existing.png');
        await writeFile(outputPath, 'old-target');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow('replace failed');

        expect(await readFile(outputPath, 'utf8')).toBe('old-target');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('removes promoted multi-page image targets when a later promotion fails', async () => {
        mocks.pdfPageCount = 2;

        const outputPath = join(tempDir, 'new-export.png');
        const firstTargetPath = join(tempDir, 'new-export-001.png');
        const secondTargetPath = join(tempDir, 'new-export-002.png');

        mocks.moveFileToMissingPath.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (targetPath === secondTargetPath) {
                throw new Error('second promotion failed');
            }

            await realFs.rename(sourcePath, targetPath);
        });

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow('second promotion failed');

        expect(existsSync(firstTargetPath)).toBe(false);
        expect(existsSync(secondTargetPath)).toBe(false);
    });

    it('retains the only backup when rollback restoration fails', async () => {
        mocks.makeSiblingTempPath.mockImplementation((targetPath: string) => `${targetPath}.tmp`);
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        const firstStagedPath = join(tempDir, 'first.staged');
        const secondStagedPath = join(tempDir, 'second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(secondTargetPath, 'old-second'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === secondStagedPath) {
                throw new Error('second promotion failed');
            }
            if (sourcePath === `${firstTargetPath}.tmp`) {
                throw new Error('first restore failed');
            }
            await realFs.rename(sourcePath, targetPath);
        });

        const failure = await promoteStagedFiles([
            {
                stagedPath: firstStagedPath,
                suffix: '',
                allowOverwrite: true,
                targetPath: firstTargetPath,
            },
            {
                stagedPath: secondStagedPath,
                suffix: '',
                allowOverwrite: true,
                targetPath: secondTargetPath,
            },
        ]).catch((error: unknown) => error);

        expect(readRollbackOutcome(failure)).toBe(RESTORED_ON_NEXT_START);
        expect(await readFile(`${firstTargetPath}.tmp`, 'utf8')).toBe('old-first');
    });

    it('rolls back publications from multiple batches and restores displaced output', async () => {
        const firstTargetPath = join(tempDir, 'transaction-first.png');
        const secondTargetPath = join(tempDir, 'transaction-second.png');
        const firstStagedPath = join(tempDir, 'transaction-first.staged');
        const secondStagedPath = join(tempDir, 'transaction-second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        const ledger = createStagedFilePublicationLedger();

        await promoteStagedFiles(
            [
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: firstTargetPath,
                },
            ],
            undefined,
            ledger,
        );
        await promoteStagedFiles(
            [
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            ledger,
        );

        await rollbackStagedFilePublications(ledger);

        expect(await readFile(firstTargetPath, 'utf8')).toBe('old-first');
        expect(existsSync(secondTargetPath)).toBe(false);
        expect(ledger.promotedFiles).toHaveLength(0);
    });

    it('backs up a destination that appears after export staging', async () => {
        const firstTargetPath = join(tempDir, 'appeared-first.png');
        const secondTargetPath = join(tempDir, 'appeared-second.png');
        const firstStagedPath = join(tempDir, 'appeared-first.staged');
        const secondStagedPath = join(tempDir, 'appeared-second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'concurrent-first'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === secondStagedPath) {
                throw new Error('second promotion failed');
            }
            await realFs.rename(sourcePath, targetPath);
        });

        await expect(
            promoteStagedFiles([
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: firstTargetPath,
                },
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: secondTargetPath,
                },
            ]),
        ).rejects.toThrow('second promotion failed');

        expect(await readFile(firstTargetPath, 'utf8')).toBe('concurrent-first');
    });

    it('keeps a file another program saves over a published image when a later promotion fails', async () => {
        const firstTargetPath = join(tempDir, 'external-first.png');
        const secondTargetPath = join(tempDir, 'external-second.png');
        const firstStagedPath = join(tempDir, 'external-first.staged');
        const secondStagedPath = join(tempDir, 'external-second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === secondStagedPath) {
                throw new Error('second promotion failed');
            }
            await realFs.rename(sourcePath, targetPath);
            if (sourcePath === firstStagedPath) {
                // Another program saves its own file over the image the export has just published.
                await writeFile(join(tempDir, 'external.part'), 'external-first');
                await realFs.rename(join(tempDir, 'external.part'), targetPath);
            }
        });

        await expect(
            promoteStagedFiles([
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: firstTargetPath,
                },
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: secondTargetPath,
                },
            ]),
        ).rejects.toThrow();

        expect(await readFile(firstTargetPath, 'utf8')).toBe('external-first');
        expect(await readFile(join(tempDir, 'external-first (original).png'), 'utf8')).toBe('old-first');
    });

    it('keeps an existing image target when source validation fails before promotion', async () => {
        mocks.pdfPageCount = 1;
        const outputPath = join(tempDir, 'source-changed.png');
        await writeFile(outputPath, 'original-output');

        await expect(
            exportPdfPagesAsImages('/tmp/input.pdf', outputPath, {
                beforePublish: async () => {
                    throw new Error('source changed during export');
                },
            }),
        ).rejects.toThrow('source changed during export');

        expect(await readFile(outputPath, 'utf8')).toBe('original-output');
        expect(readdirSync(tempDir)).toEqual(['source-changed.png']);
    });

    it('removes the staged image of an export stopped before publishing, on the next start', async () => {
        mocks.pdfPageCount = 1;
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const outputPath = join(tempDir, 'interrupted.png');
        await writeFile(join(tempDir, '.fedcba9876543210.tmp'), 'not recorded');
        await writeFile(join(tempDir, 'unrelated.tmp'), 'keep');
        // The hook never settles, so the export stops there as a killed process would.
        const publish = createStopPoint();
        void exportPdfPagesAsImages('/tmp/input.pdf', outputPath, { beforePublish: publish.stop });
        await publish.reached;
        expect(listStagedNames(tempDir)).toHaveLength(2);

        await restartAfterCrash(tempDir);

        expect(listStagedNames(tempDir)).toEqual(['.fedcba9876543210.tmp']);
        await expect(readFile(join(tempDir, 'unrelated.tmp'), 'utf8')).resolves.toBe('keep');
        expect(existsSync(outputPath)).toBe(false);
    });

    it('restores both originals when the export stops after replacing one of two targets', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(secondTargetPath, 'old-second'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const secondReplacement = createStopPoint();
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (targetPath === secondTargetPath) {
                // The process stops while the second target is being replaced.
                return secondReplacement.stop();
            }
            return realAtomicReplace.atomicReplace(sourcePath, targetPath);
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: firstTargetPath,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await secondReplacement.reached;
        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('new-first');

        await restartAfterCrash(appTempRoot);

        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('old-first');
        await expect(readFile(secondTargetPath, 'utf8')).resolves.toBe('old-second');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps the new files and removes the backups when the export stops after completing', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(secondTargetPath, 'old-second'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const publication = createStagedFilePublicationLedger(scratchPath);
        await promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: firstTargetPath,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            publication,
        );
        // Removing the backups never finishes: the process stops right after completion.
        const backupRemoval = Promise.withResolvers<undefined>();
        mocks.holdRemoval = (path) => {
            backupRemoval.resolve(undefined);
            return publication.promotedFiles.some((file) => file.backupPath === path);
        };
        void commitStagedFilePublications(publication);
        await backupRemoval.promise;
        mocks.holdRemoval = null;

        await restartAfterCrash(appTempRoot);

        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('new-first');
        await expect(readFile(secondTargetPath, 'utf8')).resolves.toBe('new-second');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps an edited target and puts its original beside it when the export stops before publishing, on the next start', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const targetPath = join(tempDir, 'first.png');
        await Promise.all([writeFile(targetPath, 'old-first'), writeFile(join(tempDir, 'first.staged'), 'new-first')]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const copied = createStopPoint();
        mocks.copyFileAtomic.mockImplementation(async (sourcePath: string, backupPath: string) => {
            await copyFile(sourcePath, backupPath);
            // The backup is complete, then the process stops before publishing.
            return copied.stop();
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await copied.reached;
        await writeFile(targetPath, 'edited-after-backup');

        await restartAfterCrash(appTempRoot);

        await expect(readFile(targetPath, 'utf8')).resolves.toBe('edited-after-backup');
        await expect(readFile(join(tempDir, 'first (original).png'), 'utf8')).resolves.toBe('old-first');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('restores the original of a replaced target that is gone on the next start', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const secondReplacement = createStopPoint();
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (targetPath === secondTargetPath) {
                // The process stops while the second target is being replaced.
                return secondReplacement.stop();
            }
            return realAtomicReplace.atomicReplace(sourcePath, targetPath);
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: firstTargetPath,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await secondReplacement.reached;
        // The replaced target is removed before the next start.
        await rm(firstTargetPath);

        await restartAfterCrash(appTempRoot);

        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('old-first');
        expect(existsSync(secondTargetPath)).toBe(false);
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    // A read-only folder or record is refused by the filesystem, except on Windows or as root.
    const modeIgnored = process.platform === 'win32' || process.getuid?.() === 0;

    // The publication runs on the real filesystem, in a real managed scratch scope.
    const usePublicationOnDisk = (appTempRoot: string) => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        return {
            using: <T>(prefix: TManagedScratch.TManagedScratchPrefix, run: (scratchPath: string) => Promise<T>) =>
                realManagedScratch.usingManagedScratchScope(prefix, appTempRoot, run),
        };
    };
    const writeOriginals = async (targets: string[]) => {
        await Promise.all(targets.map((target, index) => writeFile(target, `old-${index + 1}`)));
    };
    const readTargets = (targets: string[]) => Promise.all(targets.map((target) => readFile(target, 'utf8')));

    // Two existing targets; the process stops while the second one is being replaced.
    const crashAfterFirstReplacement = async (appTempRoot: string, firstName = 'first.png') => {
        usePublicationOnDisk(appTempRoot);
        const first = join(tempDir, firstName);
        const second = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(first, 'old-first'),
            writeFile(second, 'old-second'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const secondReplacement = createStopPoint();
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === join(tempDir, 'second.staged')) {
                return secondReplacement.stop();
            }
            return realAtomicReplace.atomicReplace(sourcePath, targetPath);
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: first,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: second,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await secondReplacement.reached;
        await expect(readFile(first, 'utf8')).resolves.toBe('new-first');
        return {
            first,
            second,
            recordPath: join(scratchPath, '.evb-scratch-record'),
        };
    };

    it.skipIf(modeIgnored)('restores the originals a PNG export replaced when recording its completion fails', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const scratch = usePublicationOnDisk(appTempRoot);
        const targets = [join(tempDir, 'page-001.png'), join(tempDir, 'page-002.png')];
        mocks.beforeAppend = refuseCompletionAppend;

        await expect(
            exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'page.png'), {
                scratch,
                beforePublish: () => writeOriginals(targets),
            }),
        ).rejects.toThrow('EACCES');

        await expect(readTargets(targets)).resolves.toEqual(['old-1', 'old-2']);
        expect(listStagedNames(tempDir)).toEqual([]);
        await expect(readdir(appTempRoot)).resolves.toEqual([]);
    });

    it('keeps a replaced target, its backup and the record when the backup line is corrupt, on the next start', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const { first, second, recordPath } = await crashAfterFirstReplacement(appTempRoot);
        const lines = (await readFile(recordPath, 'utf8')).split('\n');
        const firstBackupLine = lines.findIndex((line) => line.includes('"kind":"backup"') && JSON.parse(line).target === first);
        expect(firstBackupLine).toBeGreaterThanOrEqual(0);
        lines[firstBackupLine] = '{"kind":"backup","path":';
        await writeFile(recordPath, lines.join('\n'));

        await restartAfterCrash(appTempRoot);

        await expect(readFile(first, 'utf8')).resolves.toBe('new-first');
        await expect(readFile(second, 'utf8')).resolves.toBe('old-second');
        const hidden = await Promise.all(listStagedNames(tempDir).map((name) => readFile(join(tempDir, name), 'utf8')));
        expect(hidden).toContain('old-first');
        expect(existsSync(recordPath)).toBe(true);
    });

    it.skipIf(modeIgnored)('keeps the record of an export whose rollback failed, so the next start restores its originals', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const scratch = usePublicationOnDisk(appTempRoot);
        const targets = [join(tempDir, 'page-001.png'), join(tempDir, 'page-002.png')];
        // The folder turns read-only after the first publication: the second
        // publication and removal of the first published file both fail.
        mocks.moveFileToMissingPath
            .mockImplementationOnce(async (sourcePath: string, targetPath: string) => {
                await realAtomicReplace.moveFileToMissingPath(sourcePath, targetPath);
                await chmod(tempDir, 0o555);
            })
            .mockImplementation(realAtomicReplace.moveFileToMissingPath);
        try {
            const failure = await exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'page.png'), {
                scratch,
                beforePublish: () => writeOriginals(targets),
            }).catch((error: unknown) => error);
            expect(readRollbackOutcome(failure)).toBe(RESTORED_ON_NEXT_START);
            expect((await readdir(appTempRoot)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(1);
        } finally {
            await chmod(tempDir, 0o755);
        }

        await restartAfterCrash(appTempRoot);

        await expect(readTargets(targets)).resolves.toEqual(['old-1', 'old-2']);
        expect(listStagedNames(tempDir)).toEqual([]);
        await expect(readdir(appTempRoot)).resolves.toEqual([]);
        expect((await readdir(tempDir)).sort()).toEqual(['app-temp', 'page-001.png', 'page-002.png']);
    });

    it('keeps a target replaced after the crash and puts its original beside it under a free name, on the next start', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const { first, second } = await crashAfterFirstReplacement(appTempRoot);
        await writeFile(join(tempDir, 'first (original).png'), 'own file');
        await writeFile(join(tempDir, 'saved'), 'saved-after-crash');
        await realFs.rename(join(tempDir, 'saved'), first);

        await restartAfterCrash(appTempRoot);

        await expect(readFile(first, 'utf8')).resolves.toBe('saved-after-crash');
        await expect(readFile(join(tempDir, 'first (original).png'), 'utf8')).resolves.toBe('own file');
        await expect(readFile(join(tempDir, 'first (original 2).png'), 'utf8')).resolves.toBe('old-first');
        await expect(readFile(second, 'utf8')).resolves.toBe('old-second');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps the original of a changed target with a name at the filename limit beside it, on the next start', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        // 122 Cyrillic letters: 248 bytes with ".png", so " (original)" must shorten the stem.
        const { first, second } = await crashAfterFirstReplacement(appTempRoot, `${'б'.repeat(122)}.png`);
        await writeFile(join(tempDir, 'saved'), 'saved-after-crash');
        await realFs.rename(join(tempDir, 'saved'), first);

        await restartAfterCrash(appTempRoot);

        await expect(readFile(first, 'utf8')).resolves.toBe('saved-after-crash');
        await expect(readFile(buildOutputPathWithSuffix(first, ' (original)'), 'utf8')).resolves.toBe('old-first');
        await expect(readFile(second, 'utf8')).resolves.toBe('old-second');
        expect(listStagedNames(tempDir)).toEqual([]);
        await expect(readdir(appTempRoot)).resolves.toEqual([]);
    });

    it('preserves ascending order of unresolved entries across partial rollback retries', async () => {
        const template = join(tempDir, 'partial-rollback.png');
        const ledger = createStagedFilePublicationLedger();
        const targets = [
            join(tempDir, 'partial-0.png'),
            join(tempDir, 'partial-1.png'),
            join(tempDir, 'partial-2.png'),
            join(tempDir, 'partial-3.png'),
        ];
        let stagedIndex = 0;
        mocks.makeSiblingTempPath.mockImplementation((targetPath) => `${targetPath}.tmp-${++stagedIndex}`);

        for (const [index, targetPath] of targets.entries()) {
            const stagedPath = join(tempDir, `staged-${index}.tmp`);
            await writeFile(targetPath, `original-${index}`);
            await writeFile(stagedPath, `replacement-${index}`);
            await promoteStagedFiles(
                [
                    {
                        stagedPath,
                        targetPath,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            );
        }

        let failRestores = true;
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (failRestores && (targetPath === targets[0] || targetPath === targets[2])) {
                throw new Error(`restore failed for ${basename(targetPath)}`);
            }
            await realFs.rename(sourcePath, targetPath);
        });

        await expect(rollbackStagedFilePublications(ledger)).rejects.toMatchObject({ name: 'ImageExportRollbackError' });
        expect(ledger.promotedFiles.map((entry) => entry.targetPath)).toEqual([targets[0], targets[2]]);
        expect(await readFile(targets[1]!, 'utf8')).toBe('original-1');
        expect(await readFile(targets[3]!, 'utf8')).toBe('original-3');
        expect(await readFile(targets[0]!, 'utf8')).toBe('replacement-0');
        expect(await readFile(targets[2]!, 'utf8')).toBe('replacement-2');

        failRestores = false;
        await rollbackStagedFilePublications(ledger);
        expect(ledger.promotedFiles).toEqual([]);
        for (const [index, targetPath] of targets.entries()) {
            expect(await readFile(targetPath, 'utf8')).toBe(`original-${index}`);
        }
        // Released targets can be promoted again on the same ledger without false duplicate conflicts.
        const retryStaged = join(tempDir, 'retry-0.tmp');
        await writeFile(retryStaged, 'fresh-0');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: retryStaged,
                        targetPath: targets[0]!,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).resolves.toEqual([targets[0]]);
        await rollbackStagedFilePublications(ledger);
        expect(await readFile(targets[0]!, 'utf8')).toBe('original-0');
        expect(existsSync(template)).toBe(false);
    });

    it('clears failed-batch and stale EEXIST reservations without dropping another batch reservation on symlink races', async () => {
        const template = join(tempDir, 'shared-ledger.png');
        const ledger = createStagedFilePublicationLedger();

        const targetA = join(tempDir, 'a.png');
        const stagedA = join(tempDir, 'a.staged');
        await writeFile(stagedA, 'page-a');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: stagedA,
                        targetPath: targetA,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).resolves.toEqual([targetA]);

        // Competing writer creates b.png as a symlink to a.png after b.png is reserved.
        const targetB = join(tempDir, 'b.png');
        const stagedB = join(tempDir, 'b.staged');
        await writeFile(stagedB, 'page-b');
        let symlinkCreated = false;
        mocks.moveFileToMissingPath.mockImplementation(async (source: string, destination: string) => {
            if (!symlinkCreated && destination === targetB) {
                symlinkCreated = true;
                await symlink(targetA, destination);
            }
            return realAtomicReplace.moveFileToMissingPath(source, destination);
        });
        const publishedB = await promoteStagedFiles(
            [
                {
                    stagedPath: stagedB,
                    targetPath: targetB,
                    suffix: '',
                    allowOverwrite: false,
                },
            ],
            undefined,
            ledger,
        );
        expect(publishedB).toEqual([buildOutputPathWithSuffix(targetB, '-1')]);

        // a.png must still be protected against duplicate overwrite in a later batch.
        const dupStagedA = join(tempDir, 'dup-a.staged');
        await writeFile(dupStagedA, 'overwrite-a');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: dupStagedA,
                        targetPath: targetA,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).rejects.toThrow('Duplicate image export target');
        expect(await readFile(targetA, 'utf8')).toBe('page-a');

        // A failing batch must not leak its tentative reservations into the shared ledger.
        const batch2StagedA = join(tempDir, 'batch2-a.staged');
        const batch2StagedB = join(tempDir, 'batch2-b.staged');
        await writeFile(batch2StagedA, 'page-2');
        await writeFile(batch2StagedB, 'dup-page-b1');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: batch2StagedA,
                        targetPath: template,
                        suffix: '-page-002',
                        allowOverwrite: false,
                    },
                    {
                        stagedPath: batch2StagedB,
                        targetPath: publishedB[0]!,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).rejects.toThrow('Duplicate image export target');

        // Removing the symlink frees b.png, and page-002 was not leaked by the failed batch.
        await rm(targetB);
        const batch3StagedB = join(tempDir, 'batch3-b.staged');
        const batch3StagedPage2 = join(tempDir, 'batch3-page2.staged');
        await writeFile(batch3StagedB, 'page-b-reused');
        await writeFile(batch3StagedPage2, 'page-2-retry');
        const thirdPublished = await promoteStagedFiles(
            [
                {
                    stagedPath: batch3StagedB,
                    targetPath: targetB,
                    suffix: '',
                    allowOverwrite: false,
                },
                {
                    stagedPath: batch3StagedPage2,
                    targetPath: template,
                    suffix: '-page-002',
                    allowOverwrite: false,
                },
            ],
            undefined,
            ledger,
        );
        expect(thirdPublished).toEqual([targetB, buildOutputPathWithSuffix(template, '-page-002')]);

        await commitStagedFilePublications(ledger);
        expect(ledger.promotedFiles).toEqual([]);
        const afterCommitStaged = join(tempDir, 'after-commit.staged');
        await writeFile(afterCommitStaged, 'after-commit');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: afterCommitStaged,
                        targetPath: targetA,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).resolves.toEqual([targetA]);
        await commitStagedFilePublications(ledger);
    });
});
