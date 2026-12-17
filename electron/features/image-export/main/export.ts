import { getDjvuIndirectComponents } from '@electron/features/djvu/public';
import { createReadStream, createWriteStream } from 'node:fs';
import { mkdir, rm, stat } from 'node:fs/promises';
import { pipeline } from 'node:stream/promises';
import { basename, dirname, join } from 'node:path';
import { runDesktopEngine } from '@electron/engine';
import { te } from '@electron/te';
import { isErrnoException } from '@contracts/runtimeGuards';
import type { TImageExportProgressPhase } from '@contracts/imageExportPlatformFeature';
import { fsyncFile, fsyncDirectory } from '@electron/utils/fsyncPath';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { isReservedTempPath } from '@electron/utils/pathValidator';
import { atomicReplace, makeSiblingTempPath, moveFileToMissingPath } from '@electron/utils/atomicReplace';
import { copyFileAtomic } from '@electron/file-access/documentFileWriteAtomic';
import { getErrorMessage } from '@electron/utils/error';
import { resolveOutputPathConflict, type IStagedImageFile } from '@electron/features/image-export/main/imageExportPathPlanning';
import { IMAGE_EXPORT_FORMATS, resolveImageExportFormat } from '@pdf-core/imageExportFileName';
import {
    recordManagedScratchBackup,
    recordManagedScratchComplete,
    recordManagedScratchPaths,
    recordManagedScratchPublish,
    settlePublishedTarget,
    type TManagedScratchPrefix,
    usingManagedScratchScope,
} from '@electron/utils/managedScratchTemp';
import { readFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
interface IExportPdfOptions {
    sourceKind?: 'pdf' | 'djvu';
    pageNumbers?: number[];
    signal?: AbortSignal;
    beforePublish?: () => Promise<void> | void;
    onProgress?: (progress: IImageExportProgressUpdate) => void;
    scratch?: { using<T>(prefix: TManagedScratchPrefix, run: (scratchPath: string) => Promise<T>): Promise<T> };
}
interface IImageExportProgressUpdate {
    phase: TImageExportProgressPhase;
    processed: number;
    total: number;
    percent?: number;
}
export function validateImageExportPath(filePath: string, format = resolveImageExportFormat(filePath)) {
    if (isReservedTempPath(filePath)) {
        throw new Error('Invalid file path: cannot save into reserved application directory');
    }
    const extensions = IMAGE_EXPORT_FORMATS[format].extensions;
    if (!extensions.some((extension) => filePath.toLowerCase().endsWith(extension))) {
        throw new Error(te('errors.browser.imageExtensionMismatch', { extensions: extensions.join(', ') }));
    }
    return filePath;
}

// One publication, as the scratch record names it, so the rollback and the
// startup recovery settle it the same way.
interface IStagedFilePublication {
    targetPath: string;
    reservedKey: string;
    backupPath: string | null;
    original: IFileIdentity | null;
    published: IFileIdentity | null;
}

export interface IStagedFilePublicationLedger {
    promotedFiles: IStagedFilePublication[];
    // Normalized target paths currently reserved by promotedFiles in this ledger.
    reservedTargetPaths: Set<string>;
    // Where backups and publications are recorded, so a crash can roll them back.
    scratchPath: string | null;
}

export function createStagedFilePublicationLedger(scratchPath: string | null = null): IStagedFilePublicationLedger {
    return {
        promotedFiles: [],
        reservedTargetPaths: new Set<string>(),
        scratchPath,
    };
}

// A settled publication leaves the ledger; one that fails stays in it and in
// the scratch record, which the managed scratch owner then keeps for the next start.
// An incomplete rollback's error: its message tells a person what became of the replaced files.
export const IMAGE_EXPORT_ROLLBACK_ERROR_NAME = 'ImageExportRollbackError';

export async function rollbackStagedFilePublications(ledger: IStagedFilePublicationLedger) {
    const rollbackFailures: Error[] = [];
    const outcomes = new Set<string>();
    const unresolvedReversed: IStagedFilePublication[] = [];
    for (let index = ledger.promotedFiles.length - 1; index >= 0; index -= 1) {
        const promotedFile = ledger.promotedFiles[index]!;
        const { targetPath, backupPath } = promotedFile;
        try {
            const keptPath = await settlePublishedTarget(targetPath, backupPath, promotedFile.original, promotedFile.published);
            if (keptPath) {
                rollbackFailures.push(new Error(`${targetPath} changed during the export`));
                outcomes.add(
                    te('errors.export.originalKept', {
                        file: basename(targetPath),
                        kept: basename(keptPath),
                    }),
                );
            }
        } catch (error) {
            unresolvedReversed.push(promotedFile);
            rollbackFailures.push(
                new Error(
                    backupPath ? `Failed to restore ${targetPath} from ${backupPath}` : `Failed to remove partially promoted ${targetPath}`,
                    { cause: error },
                ),
            );
            outcomes.add(te('errors.export.restoredOnNextStart'));
        }
    }
    ledger.promotedFiles.length = 0;
    ledger.reservedTargetPaths.clear();
    for (let index = unresolvedReversed.length - 1; index >= 0; index -= 1) {
        const unresolved = unresolvedReversed[index]!;
        ledger.promotedFiles.push(unresolved);
        ledger.reservedTargetPaths.add(unresolved.reservedKey);
    }
    if (rollbackFailures.length > 0) {
        throw Object.assign(new AggregateError(rollbackFailures, [...outcomes].join(' ')), { name: IMAGE_EXPORT_ROLLBACK_ERROR_NAME });
    }
}

export async function commitStagedFilePublications(ledger: IStagedFilePublicationLedger) {
    // Written after the last publication and before any backup is removed.
    await recordManagedScratchComplete(ledger.scratchPath);
    await Promise.all(
        ledger.promotedFiles
            .flatMap((file) => file.backupPath ?? [])
            .map((backupPath) => rm(backupPath, { force: true }).catch(() => undefined)),
    );
    ledger.promotedFiles.length = 0;
    ledger.reservedTargetPaths.clear();
}

// A shared ledger collects this batch for its owner to commit or roll back. A
// scratch path, or none, commits the batch here, inside its rollback boundary.
export async function promoteStagedFiles(
    stagedFiles: IStagedImageFile[],
    signal?: AbortSignal,
    publication: IStagedFilePublicationLedger | string | null = null,
) {
    const sharedLedger = typeof publication === 'string' ? null : publication;
    const batchLedger = createStagedFilePublicationLedger(typeof publication === 'string' ? publication : publication?.scratchPath);
    const { scratchPath } = batchLedger;
    const targetPaths = sharedLedger ? sharedLedger.reservedTargetPaths : batchLedger.reservedTargetPaths;
    const batchAddedReservedKeys: string[] = [];
    const staleReservedKeys: string[] = [];
    try {
        const backupTemporaryPaths: string[] = [];
        for (const file of stagedFiles) {
            const { targetPath, reservedKey } = resolveOutputPathConflict(file, targetPaths);
            if (sharedLedger) {
                batchAddedReservedKeys.push(reservedKey);
            }
            const original = file.allowOverwrite ? await readFileIdentity(targetPath) : null;
            const published = await readFileIdentity(file.stagedPath);
            if (!published) {
                throw new Error(`Image export staged output is missing for ${file.targetPath}`);
            }
            const backupPath = original ? makeSiblingTempPath(targetPath) : null;
            batchLedger.promotedFiles.push({
                targetPath,
                reservedKey,
                backupPath,
                original,
                published,
            });
            if (backupPath && original) {
                backupTemporaryPaths.push(makeSiblingTempPath(backupPath));
                await recordManagedScratchBackup(scratchPath, backupPath, targetPath, original);
            }
            await recordManagedScratchPublish(scratchPath, targetPath, published);
        }
        // One fsync makes the whole batch's record durable before any file of it
        // is copied or replaced; recovery settles a recorded file that was not replaced yet.
        await recordManagedScratchPaths(scratchPath, backupTemporaryPaths);
        let backupTemporaryIndex = 0;
        for (const [index, promotedFile] of batchLedger.promotedFiles.entries()) {
            signal?.throwIfAborted();
            if (promotedFile.backupPath) {
                await copyFileAtomic(promotedFile.targetPath, promotedFile.backupPath, {
                    durable: true,
                    temporaryPath: backupTemporaryPaths[backupTemporaryIndex++]!,
                });
            }
            const file = stagedFiles[index]!;
            if (!file.allowOverwrite) {
                await fsyncFile(file.stagedPath);
            }
            for (;;) {
                signal?.throwIfAborted();
                try {
                    await (file.allowOverwrite ? atomicReplace : moveFileToMissingPath)(file.stagedPath, promotedFile.targetPath);
                    if (!file.allowOverwrite) {
                        await fsyncDirectory(dirname(promotedFile.targetPath));
                    }
                    break;
                } catch (error) {
                    if (file.allowOverwrite || !isErrnoException(error) || error.code !== 'EEXIST') {
                        throw error;
                    }
                    if (sharedLedger) {
                        staleReservedKeys.push(promotedFile.reservedKey);
                    }
                    const replacement = resolveOutputPathConflict(file, targetPaths);
                    promotedFile.targetPath = replacement.targetPath;
                    promotedFile.reservedKey = replacement.reservedKey;
                    if (sharedLedger) {
                        batchAddedReservedKeys.push(replacement.reservedKey);
                    }
                    // Record and flush the replacement candidate before installing it.
                    await recordManagedScratchPublish(scratchPath, promotedFile.targetPath, promotedFile.published!);
                    await recordManagedScratchPaths(scratchPath, []);
                }
            }
        }
        signal?.throwIfAborted();
        const publishedPaths = batchLedger.promotedFiles.map((file) => file.targetPath);
        if (sharedLedger) {
            for (const staleKey of staleReservedKeys) {
                sharedLedger.reservedTargetPaths.delete(staleKey);
            }
            for (const promotedFile of batchLedger.promotedFiles) {
                sharedLedger.promotedFiles.push(promotedFile);
            }
        } else {
            await commitStagedFilePublications(batchLedger);
        }
        return publishedPaths;
    } catch (error) {
        if (sharedLedger) {
            for (const reservedKey of batchAddedReservedKeys) {
                sharedLedger.reservedTargetPaths.delete(reservedKey);
            }
        }
        await Promise.all(stagedFiles.map((stagedFile) => rm(stagedFile.stagedPath, { force: true }).catch(() => undefined)));
        await rollbackStagedFilePublications(batchLedger).catch((rollbackError: unknown) => {
            throw new AggregateError([error, rollbackError], getErrorMessage(error), { cause: error });
        });
        throw error;
    }
}

function usingExportScratch<T>(options: IExportPdfOptions, prefix: TManagedScratchPrefix, run: (scratchPath: string) => Promise<T>) {
    return options.scratch?.using ? options.scratch.using(prefix, run) : usingManagedScratchScope(prefix, getAppTempDir(), run);
}

async function publishImages(source: string, targetPath: string, multi: boolean, options: IExportPdfOptions) {
    const format = multi ? 'multipage-tiff' : resolveImageExportFormat(targetPath);
    validateImageExportPath(targetPath, format === 'multipage-tiff' ? 'tiff' : format);
    const { signal, pageNumbers } = options;
    return usingExportScratch(options, 'pdfExport-', async (scratch) => {
        const components = options.sourceKind === 'djvu' ? await getDjvuIndirectComponents(source, signal ? { signal } : {}) : [];
        const { output, report } = await runDesktopEngine<'image-export'>(
            {
                kind: 'image-export',
                options: {
                    format,
                    source: options.sourceKind ?? 'pdf',
                    desktop: true,
                    ...(components.length ? { components: components.map(({ id }) => id) } : {}),
                    ...(pageNumbers ? { pageNumbers } : {}),
                },
            },
            [source, ...components.map(({ path }) => path)],
            {
                outputPath: join(scratch, 'images'),
                scratch,
                signal,
                onProgress: (done, count) => {
                    const total = multi ? count / 2 : count;
                    const combining = done > total;
                    options.onProgress?.({
                        phase: combining ? 'combining' : 'rendering',
                        processed: combining ? done - total : done,
                        total,
                        percent: Math.min(99, (done / count) * 100),
                    });
                },
            },
        );
        if (!output || !report.files.length) {
            throw new Error('Image export did not produce any files');
        }
        await mkdir(dirname(targetPath), { recursive: true });
        const staged = report.files.map(({ suffix }) => ({
            targetPath,
            suffix,
            stagedPath: makeSiblingTempPath(targetPath),
            allowOverwrite: report.files.length === 1,
        }));
        await recordManagedScratchPaths(
            scratch,
            staged.map((file) => file.stagedPath),
        );
        try {
            for (const [i, file] of staged.entries()) {
                signal?.throwIfAborted();
                const { offset, length } = report.files[i]!;
                await pipeline(
                    createReadStream(output, { start: offset, end: offset + length - 1 }),
                    createWriteStream(file.stagedPath, { flags: 'wx' }),
                    { signal },
                );
                if ((await stat(file.stagedPath)).size !== length) {
                    throw new Error('Incomplete staged image');
                }
            }
            signal?.throwIfAborted();
            await options.beforePublish?.();
            return await promoteStagedFiles(staged, signal, scratch);
        } finally {
            await Promise.allSettled(staged.map((file) => rm(file.stagedPath, { force: true })));
        }
    });
}

export function exportPdfPagesAsImages(source: string, target: string, options: IExportPdfOptions = {}) {
    return publishImages(source, target, false, options);
}

export function exportPdfAsMultiPageTiff(source: string, target: string, options: IExportPdfOptions = {}) {
    return publishImages(source, target, true, options);
}
