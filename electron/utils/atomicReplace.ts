import { randomBytes } from 'node:crypto';
import { chmod, link, lstat, open, readFile, copyFile, rename, stat, unlink, writeFile } from 'fs/promises';
import { dirname, join } from 'path';
import * as v from 'valibot';
import { isErrnoException } from '@contracts/runtimeGuards';
import { isNoHardLinkError } from '@electron/utils/isNoHardLinkError';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { assertNoSymlinkPathSegments } from '@electron/file-access/assertNoSymlinkPathSegments';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { markActiveWorkingCopyMutationCommitStarted } from '@electron/file-access/workingCopyMutationCommitSignal';
import { assertPathMatchesSaveWitnessSnapshot, capturePathSaveWitness } from '@electron/file-access/originalPathSaveWitness';
import {
    deserializeSnapshot,
    journalSnapshotSchema,
    type IOriginalPathSaveJournalSnapshot,
} from '@electron/file-access/originalPathSnapshot';
import { fsyncDirectory, fsyncFile as fsyncPath } from '@electron/utils/fsyncPath';
import { isSameFile } from '@electron/utils/fileIdentity';

const logger = createLogger('atomicReplace');
const ATOMIC_REPLACE_JOURNAL_VERSION = 1;
const WINDOWS_FALLBACK_CODES = new Set<string | number>(['EACCES', 'EBUSY', 'EPERM', 'ENOTEMPTY']);
const WINDOWS_TRANSIENT_LOCK_CODES = new Set<string | number>(['EBUSY', 'EPERM', 'EACCES']);
export const WINDOWS_TRANSIENT_LOCK_RETRY_DELAYS_MS = [10, 25, 50, 100, 200] as const;

export type TPathState = 'regular-file' | 'missing' | 'unknown-or-unsafe';

export interface IWindowsRetryBudget {
    nextDelayMs: () => number | undefined;
}

export interface IWindowsRetryOptions {
    platform?: NodeJS.Platform;
    delaysMs?: readonly number[];
    sleep?: (ms: number) => Promise<void>;
    isRetryable?: (error: unknown) => boolean;
    budget?: IWindowsRetryBudget | undefined;
}

export function createWindowsRetryBudget(options?: Pick<IWindowsRetryOptions, 'delaysMs'>): IWindowsRetryBudget {
    const delays = options?.delaysMs ?? WINDOWS_TRANSIENT_LOCK_RETRY_DELAYS_MS;
    let index = 0;
    return {
        nextDelayMs() {
            if (index >= delays.length) {
                return undefined;
            }
            const delayMs = delays[index]!;
            index += 1;
            return delayMs;
        },
    };
}

function getRetryBudget(options: IWindowsRetryOptions | undefined): IWindowsRetryBudget {
    return options?.budget ?? createWindowsRetryBudget(options);
}

async function retryOnWindowsTransientLockWithBudget<T>(
    operation: () => Promise<T>,
    options: IWindowsRetryOptions | undefined,
    budget: IWindowsRetryBudget,
): Promise<T> {
    const platform = options?.platform ?? process.platform;
    if (platform !== 'win32') {
        return operation();
    }
    const sleep = options?.sleep ?? defaultSleep;
    const isRetryable = options?.isRetryable ?? isWindowsTransientLockError;
    for (;;) {
        try {
            return await operation();
        } catch (error) {
            if (!isRetryable(error)) {
                throw error;
            }
            const delayMs = budget.nextDelayMs();
            if (delayMs === undefined) {
                throw error;
            }
            await sleep(delayMs);
        }
    }
}

function defaultSleep(ms: number) {
    return new Promise<void>((resolve) => {
        setTimeout(resolve, ms);
    });
}

export function isWindowsTransientLockError(error: unknown): boolean {
    return isErrnoException(error) && WINDOWS_TRANSIENT_LOCK_CODES.has(error.code ?? '');
}

/**
 * Retries transient Windows sharing/lock errors (`EBUSY`, `EPERM`, `EACCES`) on a
 * bounded backoff schedule. Adds zero timers or overhead on non-Windows or when the
 * first attempt succeeds.
 */
export async function retryOnWindowsTransientLock<T>(operation: () => Promise<T>, options: IWindowsRetryOptions = {}): Promise<T> {
    return retryOnWindowsTransientLockWithBudget(operation, options, getRetryBudget(options));
}

async function retryPreDisplacementRename(
    operation: () => Promise<void>,
    assertDestinationCurrent: (() => Promise<void>) | undefined,
    options: IWindowsRetryOptions | undefined,
    budget: IWindowsRetryBudget,
) {
    let attempt = 0;
    await retryOnWindowsTransientLockWithBudget(
        async () => {
            if (attempt > 0 && assertDestinationCurrent) {
                await assertDestinationCurrent();
            }
            attempt += 1;
            await operation();
        },
        options,
        budget,
    );
}

const windowsAtomicReplaceJournalSchema = v.object({
    version: v.literal(ATOMIC_REPLACE_JOURNAL_VERSION),
    sourcePath: v.string(),
    destinationPath: v.string(),
    backupPath: v.string(),
    destinationSnapshot: journalSnapshotSchema,
    sourceSnapshot: journalSnapshotSchema,
});

interface IWindowsAtomicReplaceJournal {
    version: typeof ATOMIC_REPLACE_JOURNAL_VERSION;
    sourcePath: string;
    destinationPath: string;
    backupPath: string;
    destinationSnapshot: IOriginalPathSaveJournalSnapshot;
    sourceSnapshot: IOriginalPathSaveJournalSnapshot;
}

function attachFailureReceipt(error: Error, receipt: IFailureReceipt | undefined) {
    if (!receipt) {
        return error;
    }
    try {
        if (!Object.hasOwn(error, 'failure')) {
            Object.defineProperty(error, 'failure', {
                configurable: true,
                value: receipt,
            });
        }
    } catch {
        // A diagnostic receipt must never change the atomic replacement outcome.
    }
    return error;
}

function randomSuffix() {
    return randomBytes(8).toString('hex');
}

export async function fsyncParentDirectory(filePath: string) {
    await fsyncDirectory(dirname(filePath)).catch(() => undefined);
}

export async function inspectPathState(filePath: string): Promise<TPathState> {
    try {
        return (await stat(filePath)).isFile() ? 'regular-file' : 'unknown-or-unsafe';
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return 'missing';
        }
        return 'unknown-or-unsafe';
    }
}

async function assertFileExists(filePath: string, context: string) {
    if ((await inspectPathState(filePath)) === 'regular-file') {
        return;
    }

    throw new Error(`${context}: destination "${filePath}" is missing after atomic replace`);
}

function atomicReplaceJournalPath(destinationPath: string) {
    return `${destinationPath}.evb-atomic-replace.json`;
}

const OWNED_BACKUP_SUFFIX = /^[0-9a-f]{16}$/u;

function isOwnedAtomicReplaceBackupPath(destinationPath: string, backupPath: unknown): backupPath is string {
    const prefix = `${destinationPath}.bak-`;
    return typeof backupPath === 'string' && backupPath.startsWith(prefix) && OWNED_BACKUP_SUFFIX.test(backupPath.slice(prefix.length));
}

async function readWindowsAtomicReplaceJournal(destinationPath: string, retryOptions?: IWindowsRetryOptions) {
    const path = atomicReplaceJournalPath(destinationPath);
    let value: unknown;
    try {
        const raw = await retryOnWindowsTransientLock(() => readFile(path, 'utf8'), retryOptions);
        value = JSON.parse(raw) as unknown;
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return undefined;
        }
        throw new Error(`Windows atomic replace journal is unreadable: ${path}`, { cause: error });
    }
    const parsed = v.safeParse(windowsAtomicReplaceJournalSchema, value);
    if (
        !parsed.success ||
        parsed.output.destinationPath !== destinationPath ||
        !isOwnedAtomicReplaceBackupPath(destinationPath, parsed.output.backupPath) ||
        deserializeSnapshot(parsed.output.destinationSnapshot) === null ||
        deserializeSnapshot(parsed.output.sourceSnapshot) === null
    ) {
        throw new Error(`Windows atomic replace journal is invalid: ${path}`);
    }
    return parsed.output satisfies IWindowsAtomicReplaceJournal;
}

export async function recoverWindowsAtomicReplace(
    destinationPath: string,
    options: { windowsRetry?: IWindowsRetryOptions | undefined } = {},
): Promise<boolean> {
    const retryOptions = options.windowsRetry;
    const journal = await readWindowsAtomicReplaceJournal(destinationPath, retryOptions);
    if (!journal) {
        return false;
    }
    assertNoSymlinkPathSegments(destinationPath);
    assertNoSymlinkPathSegments(journal.backupPath);
    const [destinationState, backupState] = await Promise.all([inspectPathState(destinationPath), inspectPathState(journal.backupPath)]);
    if (destinationState === 'unknown-or-unsafe') {
        throw new Error(`Windows atomic replace recovery could not inspect destination "${destinationPath}"`);
    }
    if (backupState === 'unknown-or-unsafe') {
        throw new Error(`Windows atomic replace recovery could not inspect backup "${journal.backupPath}"`);
    }
    if (destinationState === 'regular-file') {
        const sourceFullySampled = BigInt(journal.sourceSnapshot.size) <= 3n * 64n * 1024n;
        const validateDestinationAndBackup = async (requireBackup: boolean) => {
            if (requireBackup) {
                const [currentDstState, currentBackupState] = await Promise.all([
                    inspectPathState(destinationPath),
                    inspectPathState(journal.backupPath),
                ]);
                if (currentDstState !== 'regular-file') {
                    throw new Error(`Windows atomic replace recovery destination changed before backup cleanup "${destinationPath}"`);
                }
                if (currentBackupState === 'missing') {
                    return false;
                }
                if (currentBackupState !== 'regular-file') {
                    throw new Error(`Windows atomic replace recovery could not inspect backup "${journal.backupPath}"`);
                }
                await assertPathMatchesSaveWitnessSnapshot(journal.backupPath, journal.destinationSnapshot, { contentOnly: true });
            }
            // The destination holds the recorded new file (renamed into place; when
            // <= 192 KiB the 3x64 KiB sample covers 100% of bytes so FAT32 inode
            // renumbering is safely accepted when mtime/size/content match) or the
            // old one (never displaced, or linked back from the verified backup
            // before backup unlink), even when cleanup removed the backup first.
            const linkedFromBackup = requireBackup && (await isSameFile(destinationPath, journal.backupPath));
            if (!linkedFromBackup) {
                await assertPathMatchesSaveWitnessSnapshot(destinationPath, journal.sourceSnapshot, {
                    allowBackupMetadataChange: true,
                    ...(sourceFullySampled ? { ignoreIdentity: true } : {}),
                })
                    .catch(() =>
                        assertPathMatchesSaveWitnessSnapshot(destinationPath, journal.destinationSnapshot, {
                            allowBackupMetadataChange: true,
                        }),
                    )
                    .catch(() => {
                        throw new Error(`Windows atomic replace recovery refused to overwrite destination "${destinationPath}"`);
                    });
            }
            return true;
        };
        await validateDestinationAndBackup(backupState === 'regular-file');
        if (backupState === 'regular-file') {
            let attempt = 0;
            await retryOnWindowsTransientLock(async () => {
                if (attempt > 0 && !(await validateDestinationAndBackup(true))) {
                    return;
                }
                attempt += 1;
                await unlink(journal.backupPath);
            }, retryOptions);
        }
        await retryOnWindowsTransientLock(() => unlink(atomicReplaceJournalPath(destinationPath)), retryOptions);
        return true;
    }

    if (backupState !== 'regular-file') {
        throw new Error(`Windows atomic replace recovery is missing its owned backup for "${destinationPath}"`);
    }
    // Validate the backup witness before restoring it into a missing destination.
    await assertPathMatchesSaveWitnessSnapshot(journal.backupPath, journal.destinationSnapshot, { contentOnly: true });
    await moveFileToMissingPath(journal.backupPath, destinationPath, { windowsRetry: retryOptions });
    await assertPathMatchesSaveWitnessSnapshot(destinationPath, journal.destinationSnapshot, { contentOnly: true });
    await retryOnWindowsTransientLock(() => unlink(atomicReplaceJournalPath(destinationPath)), retryOptions);
    return true;
}

async function createRestoreFailureError(dst: string, backupPath: string, promotionError: unknown, restoreError: unknown) {
    const [dstState, backupState] = await Promise.all([inspectPathState(dst), inspectPathState(backupPath)]);
    return new Error(
        `Atomic replace failed and backup restore failed for "${dst}". ` +
            `Promotion error: ${getErrorMessage(promotionError)}. ` +
            `Restore error: ${getErrorMessage(restoreError)}. ` +
            `Backup path: "${backupPath}" (state: ${backupState}). ` +
            `Destination state: ${dstState}.`,
    );
}

export function makeSiblingTempPath(targetPath: string) {
    return join(dirname(targetPath), `.${randomSuffix()}.tmp`);
}

/** Moves a complete file into an absent path; no-link volumes use rename. */
export async function moveFileToMissingPath(
    sourcePath: string,
    destinationPath: string,
    options: { windowsRetry?: IWindowsRetryOptions | undefined; ignoreSourceUnlinkError?: boolean } = {},
) {
    const retryOptions = options.windowsRetry;
    try {
        await retryOnWindowsTransientLock(() => link(sourcePath, destinationPath), retryOptions);
    } catch (error) {
        if (!isNoHardLinkError(error)) {
            throw error;
        }
        // A no-link volume still refuses an entry already present. Node cannot
        // make this check and the following rename one no-replace operation.
        await retryOnWindowsTransientLock(async () => {
            const destination = await lstat(destinationPath).catch((lookupError: unknown) => {
                if (isErrnoException(lookupError) && lookupError.code === 'ENOENT') {
                    return null;
                }
                throw lookupError;
            });
            if (destination) {
                throw Object.assign(new Error(`File exists: ${destinationPath}`), { code: 'EEXIST' });
            }
            await rename(sourcePath, destinationPath);
        }, retryOptions);
        return;
    }
    try {
        await retryOnWindowsTransientLock(() => unlink(sourcePath), retryOptions);
    } catch (unlinkError) {
        if (options.ignoreSourceUnlinkError && !(isErrnoException(unlinkError) && unlinkError.code === 'ENOENT')) {
            logger.warn('Failed to remove staging link after atomic install', {
                sourcePath,
                destinationPath,
                errorMessage: getErrorMessage(unlinkError),
            });
            return;
        }
        if (!(isErrnoException(unlinkError) && unlinkError.code === 'ENOENT')) {
            throw unlinkError;
        }
    }
}

/** Detach shared staging before opening the inode to chmod and durably publish. */
async function prepareReplacement(
    srcTemp: string,
    dst: string,
    durable: boolean,
    platform: NodeJS.Platform,
    retryOptions: IWindowsRetryOptions | undefined,
    preDisplacementBudget: IWindowsRetryBudget,
) {
    const [staged, replaced] = await Promise.all([stat(srcTemp), platform === 'win32' ? null : stat(dst).catch(() => null)]);
    const mode = replaced && (staged.mode & 0o7777) !== (replaced.mode & 0o7777) ? replaced.mode & 0o7777 : undefined;
    if (mode !== undefined && staged.nlink !== 1) {
        const ownCopy = `${srcTemp}.mode`;
        try {
            await copyFile(srcTemp, ownCopy);
            await rename(ownCopy, srcTemp);
        } finally {
            await unlink(ownCopy).catch(() => undefined);
        }
    }
    const handle = durable
        ? await retryOnWindowsTransientLockWithBudget(
              () => open(srcTemp, platform === 'win32' ? 'r+' : 'r'),
              retryOptions,
              preDisplacementBudget,
          )
        : undefined;
    try {
        if (mode !== undefined) {
            await chmod(srcTemp, mode).catch(async (error: unknown) => {
                if (((await stat(srcTemp)).mode & ~mode & 0o777) !== 0) {
                    throw error;
                }
                logger.warn('Could not keep file permissions', { destination: dst, errorMessage: getErrorMessage(error) });
            });
        }
        await handle?.sync();
    } finally {
        await handle?.close();
    }
}

export async function atomicReplace(
    srcTemp: string,
    dst: string,
    options: {
        /** Within-run caches can skip durability fsyncs. */
        durable?: boolean;
        assertDestinationCurrent?: () => Promise<void>;
        /** Save-owned path that retains the exact revision displaced at publication. */
        destinationBackupPath?: string;
        /** With a backup path: swaps the two files in one step where it can, or answers false with nothing moved. */
        exchange?: (srcTemp: string, dst: string) => Promise<boolean>;
        markMutationCommitStarted?: boolean;
        windowsRetry?: IWindowsRetryOptions | undefined;
    } = {},
) {
    assertNoSymlinkPathSegments(srcTemp);
    assertNoSymlinkPathSegments(dst);
    const retryOptions = options.windowsRetry;
    const postDisplacementRetry = retryOptions?.budget ? { ...retryOptions, budget: undefined } : retryOptions;
    const platform = retryOptions?.platform ?? process.platform;
    if (platform === 'win32') {
        await recoverWindowsAtomicReplace(dst, { windowsRetry: postDisplacementRetry });
    }
    const durable = options.durable !== false;
    const preDisplacementBudget = getRetryBudget(retryOptions);
    await prepareReplacement(srcTemp, dst, durable, platform, retryOptions, preDisplacementBudget);
    if (options.assertDestinationCurrent) {
        await options.assertDestinationCurrent();
    }
    if (options.markMutationCommitStarted !== false) {
        markActiveWorkingCopyMutationCommitStarted();
    }
    if (options.destinationBackupPath !== undefined) {
        const backupPath = options.destinationBackupPath;
        assertNoSymlinkPathSegments(backupPath);
        if (platform !== 'win32' && (await options.exchange?.(srcTemp, dst))) {
            await moveFileToMissingPath(srcTemp, backupPath, { windowsRetry: postDisplacementRetry });
            await fsyncPath(backupPath);
            await fsyncParentDirectory(dst);
            return;
        }
        await retryPreDisplacementRename(
            () => rename(dst, backupPath),
            options.assertDestinationCurrent,
            retryOptions,
            preDisplacementBudget,
        );
        await fsyncPath(backupPath);
        await moveFileToMissingPath(srcTemp, dst, { windowsRetry: postDisplacementRetry });
        await fsyncParentDirectory(dst);
        return;
    }

    if (platform !== 'win32') {
        await rename(srcTemp, dst);
        if (durable) {
            await fsyncParentDirectory(dst);
        }
        return;
    }

    // Node's Windows rename uses the same-name replacement primitive. Keep
    // this as the first choice so the destination name never disappears.
    try {
        await retryPreDisplacementRename(() => rename(srcTemp, dst), options.assertDestinationCurrent, retryOptions, preDisplacementBudget);
    } catch (error) {
        if (!isErrnoException(error) || !WINDOWS_FALLBACK_CODES.has(error.code ?? '') || (await inspectPathState(dst)) !== 'regular-file') {
            throw error;
        }

        // A reader that denies delete sharing can reject the one-call
        // replacement. The fallback keeps an exact durable ownership record
        // before moving the old destination aside. Recovery only links that
        // recorded backup into a still-missing destination.
        const destinationWitness = await capturePathSaveWitness(dst);
        const sourceWitness = await capturePathSaveWitness(srcTemp);
        if (!destinationWitness || !sourceWitness) {
            throw error;
        }
        const backupPath = `${dst}.bak-${randomSuffix()}`;
        const preDisplacementRetry = { ...retryOptions, budget: preDisplacementBudget };
        await writeJsonAtomic(
            atomicReplaceJournalPath(dst),
            {
                version: ATOMIC_REPLACE_JOURNAL_VERSION,
                sourcePath: srcTemp,
                destinationPath: dst,
                backupPath,
                destinationSnapshot: destinationWitness.getSnapshotForJournal(),
                sourceSnapshot: sourceWitness.getSnapshotForJournal(),
            } satisfies IWindowsAtomicReplaceJournal,
            { markMutationCommitStarted: false, windowsRetry: preDisplacementRetry },
        );

        try {
            // The witnesses above describe the bytes present now. The admitted
            // original is checked again right before it is moved aside.
            await options.assertDestinationCurrent?.();
            await retryPreDisplacementRename(
                () => rename(dst, backupPath),
                options.assertDestinationCurrent,
                retryOptions,
                preDisplacementBudget,
            );
            await moveFileToMissingPath(srcTemp, dst, {
                windowsRetry: postDisplacementRetry,
                ignoreSourceUnlinkError: true,
            });
        } catch (promotionError) {
            const [backupState, dstState] = await Promise.all([inspectPathState(backupPath), inspectPathState(dst)]);
            if (backupState === 'missing' && dstState === 'regular-file') {
                await retryOnWindowsTransientLock(() => unlink(atomicReplaceJournalPath(dst)), postDisplacementRetry).catch(
                    () => undefined,
                );
            } else if (backupState === 'unknown-or-unsafe' || dstState === 'unknown-or-unsafe') {
                // Keep the recovery journal intact whenever backup or destination state
                // cannot be confirmed, and preserve the primary promotion error.
                throw promotionError;
            } else {
                try {
                    await recoverWindowsAtomicReplace(dst, { windowsRetry: postDisplacementRetry });
                } catch (restoreError) {
                    const receipt = logger.error(
                        'Failed to restore backup after atomic replace failure',
                        {
                            code: 'MAIN_ATOMIC_REPLACE_RESTORE_FAILED',
                            cause: restoreError,
                        },
                        { errorMessage: getErrorMessage(restoreError) },
                    );
                    throw attachFailureReceipt(await createRestoreFailureError(dst, backupPath, promotionError, restoreError), receipt);
                }
            }
            throw promotionError;
        }

        await assertFileExists(dst, 'Atomic replace completed');
        await fsyncParentDirectory(dst);
        let backupRemoved = false;
        try {
            await retryOnWindowsTransientLock(() => unlink(backupPath), postDisplacementRetry);
            backupRemoved = true;
        } catch (cleanupError) {
            if (isErrnoException(cleanupError) && cleanupError.code === 'ENOENT') {
                backupRemoved = true;
            } else {
                logger.warn('Failed to remove atomic replace backup', { backupPath, errorMessage: getErrorMessage(cleanupError) });
            }
        }
        if (backupRemoved) {
            await retryOnWindowsTransientLock(() => unlink(atomicReplaceJournalPath(dst)), postDisplacementRetry).catch(() => undefined);
        }
        return;
    }
    await assertFileExists(dst, 'Atomic replace completed');
    await fsyncParentDirectory(dst);
}

/** Writes JSON through a sibling temp file and publishes it with `atomicReplace`. */
export async function writeJsonAtomic(path: string, value: unknown, options: Parameters<typeof atomicReplace>[2] = {}) {
    const temporaryPath = makeSiblingTempPath(path);
    try {
        await writeFile(temporaryPath, `${JSON.stringify(value)}\n`, 'utf8');
        await atomicReplace(temporaryPath, path, options);
    } catch (error) {
        await unlink(temporaryPath).catch(() => undefined);
        throw error;
    }
}
