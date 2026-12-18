import { execFile } from 'node:child_process';
import { constants, statSync, type BigIntStats } from 'node:fs';
import { open, rm, truncate, type FileHandle } from 'node:fs/promises';
import { basename, dirname, join } from 'node:path';
import { promisify } from 'node:util';
import { contentWitness, sameWitness } from '@document-store/contentWitness';
import type { IPendingPublish, IPublicationPort, IPublishSource, ISettleExpectedContent } from '@document-store/documentDirectory';
import { copyNewFile } from '@document-store/nodeStorePort';
import { isErrnoException } from '@contracts/runtimeGuards';
import { resolveNativeProcessSupervisorPath } from '@electron/native-tools/resolveNativeToolsBase';
import {
    atomicReplace,
    createWindowsRetryBudget,
    fsyncParentDirectory,
    makeSiblingTempPath,
    moveFileToMissingPath,
    recoverWindowsAtomicReplace,
    retryOnWindowsTransientLock,
    type IWindowsRetryOptions,
} from '@electron/utils/atomicReplace';
import { keepOriginalBeside } from '@electron/utils/boundedPathComponent';
import { isSameFile } from '@electron/utils/fileIdentity';
import { assertNoSymlinkPathSegments } from '@electron/file-access/assertNoSymlinkPathSegments';
import { rememberKeptOriginal } from '@electron/file-access/keptOriginalNotices';
import { withOriginalPathMutationLock } from '@electron/file-access/withOriginalPathMutationLock';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('document-publication');

const isMissing = (error: unknown) => isErrnoException(error) && error.code === 'ENOENT';

/** `stat` of `path`, or `null` when nothing is there. Synchronous, as metadata reads on Windows must be (ADR 0001). */
function statOrNull(path: string) {
    try {
        return statSync(path, { bigint: true });
    } catch (error) {
        if (isMissing(error)) {
            return null;
        }
        throw error;
    }
}

/**
 * A file version's metadata fact: its size, its modification time at the precision the platform records, and its
 * identity (device and inode; on Windows the volume serial and file id). A file another program put in its place
 * differs even with the same size and time; a rename keeps all four, so a published copy's fact survives its
 * install, except where a rename renumbers the file (see `renumbered`). An edit in place that restores the
 * modification time goes unseen: telling it apart takes reading the content. Facts of the earlier `file-v1` form,
 * size and time only, never equal these.
 */
export const metadataFact = (stats: BigIntStats) => `file-v2:${stats.size}:${stats.mtimeNs}:${stats.dev}:${stats.ino}`;

/**
 * Whether two metadata facts differ in the file id alone. FAT32 under Windows numbers a file by where its directory
 * entry lies, so a rename gives the same file a new id and keeps its size, time and volume (#353). Only the bytes
 * then tell that file from another program's file with the same size and time.
 */
function renumbered(left: string | null | undefined, right: string | null | undefined) {
    const withoutId = (fact: string) => fact.slice(0, fact.lastIndexOf(':'));
    return !!left && !!right && left !== right && left.startsWith('file-v2:') && withoutId(left) === withoutId(right);
}

/** The content witness of the first `size` bytes behind `handle`. */
function handleContent(handle: FileHandle, size: number) {
    return contentWitness(size, async (offset, length) => {
        const bytes = new Uint8Array(length);
        let done = 0;
        while (done < length) {
            const { bytesRead } = await handle.read(bytes, done, length - done, offset + done);
            if (bytesRead === 0) {
                break;
            }
            done += bytesRead;
        }
        return bytes.subarray(0, done);
    });
}

/** The content witness of the first `size` bytes of the file at `path`: one full read. */
async function pathContent(path: string, size: number) {
    const handle = await open(path, 'r');
    try {
        return await handleContent(handle, size);
    } finally {
        await handle.close();
    }
}

/** The metadata fact of the file at `path` and, with `content`, its content witness (one full read); `null` when missing. */
async function fileWitness(path: string, content = false) {
    const stats = statOrNull(path);
    if (!stats || !content) {
        return stats && metadataFact(stats);
    }
    return `${metadataFact(stats)} ${await pathContent(path, Number(stats.size))}`;
}

/** Where a save moves the PDF it replaces until it knows whose bytes those were; one name per PDF. */
function displacedPath(destination: string) {
    return join(dirname(destination), `.${basename(destination)}.evb-replaced`);
}

/**
 * The file a save's check accepted at the PDF: its metadata fact, its bytes read through a handle opened before the
 * check, and `release`, which closes that handle.
 */
interface ICheckedDestination {
    fact: string;
    content?: ((size: number) => Promise<string>) | undefined;
    release?: () => Promise<void>;
}

/**
 * Whether the file moved aside at `displaced`, found with `stats`, is the `baseline` or the file the save's check
 * accepted. By metadata, which a rename keeps; on a volume whose renames renumber files, by its bytes against the
 * accepted file's. A read that fails proves nothing.
 */
async function isVersionBefore(displaced: string, stats: BigIntStats, baseline: string | null, checked?: ICheckedDestination) {
    const fact = metadataFact(stats);
    if (sameWitness(fact, checked?.fact) || sameWitness(fact, baseline)) {
        return true;
    }
    if (!checked?.content || !renumbered(fact, checked.fact)) {
        return false;
    }
    const size = Number(stats.size);
    const [accepted, found] = await Promise.all([
        checked.content(size).catch(() => undefined),
        pathContent(displaced, size).catch(() => null),
    ]);
    return accepted === found;
}

/**
 * Ends what a save left of the PDF it displaced: put back when the save never installed its bytes, removed when the
 * PDF still holds what the save `installed` and the displaced bytes were the `baseline` EVB last read or wrote (or the
 * very file the save's check read, `checked`), and otherwise kept beside the PDF under a visible "(original)" name with
 * a notice, since another program wrote one of the two. Returns that name.
 */
async function settleDisplacedOriginal(
    destination: string,
    baseline: string | null,
    installed = true,
    checked?: ICheckedDestination,
    windowsRetry?: IWindowsRetryOptions,
) {
    const displaced = displacedPath(destination);
    const found = statOrNull(displaced);
    if (!found) {
        return undefined;
    }
    if (!statOrNull(destination)) {
        try {
            await moveFileToMissingPath(displaced, destination, { windowsRetry });
            await fsyncParentDirectory(destination);
            return undefined;
        } catch (error) {
            if (!isErrnoException(error) || error.code !== 'EEXIST') {
                throw error;
            }
            if (await isSameFile(destination, displaced)) {
                await retryOnWindowsTransientLock(() => rm(displaced, { force: true }), windowsRetry);
                await fsyncParentDirectory(destination);
                return undefined;
            }
            // A foreign file appeared at `destination` while restoring the displaced original;
            // never overwrite it — keep the displaced original beside it instead.
            return keepOriginalBeside(displaced, destination, (keptPath) => rememberKeptOriginal(destination, keptPath));
        }
    }
    if (await isSameFile(destination, displaced)) {
        await retryOnWindowsTransientLock(() => rm(displaced, { force: true }), windowsRetry);
        await fsyncParentDirectory(destination);
        return undefined;
    }
    if (installed && (await isVersionBefore(displaced, found, baseline, checked))) {
        // Where a delete is not immediate (FAT, exFAT under Windows), an open handle would keep the name until closed.
        await checked?.release?.();
        await retryOnWindowsTransientLock(() => rm(displaced, { force: true }), windowsRetry);
        return undefined;
    }
    return keepOriginalBeside(displaced, destination, (keptPath) => rememberKeptOriginal(destination, keptPath));
}

/** A file name `makeSiblingTempPath` gives: the only kind of file beside a PDF that settling a save removes. */
const SIBLING_TEMP_NAME = /^\.[0-9a-f]{16}\.tmp$/u;

/**
 * Whether the name a save staged its copy at holds nothing of anyone else's: it is missing, the save staged no
 * witness yet, or it still holds the `staged` copy. Otherwise an exchange left there the version it displaced.
 */
function holdsOnlyStagedCopy(temp: string, staged: string | undefined) {
    const found = statOrNull(temp);
    return !found || staged === undefined || sameWitness(metadataFact(found), staged);
}

/**
 * Settles a save a crash or a failure interrupted: removes the copy it staged beside the PDF, which its record names,
 * and the save finished only if the PDF is the file it was publishing, whose metadata it staged. A staging name that
 * holds the version an exchange displaced is moved where the save keeps that version, or kept as "(original)" when
 * that name is taken, and never deleted. Returns the PDF's witness afterwards; throws while the PDF cannot be read,
 * so the document keeps the save to settle later.
 */
function settleInterruptedPublish(
    { destination, witness: published, temp }: IPendingPublish,
    baseline: string | null,
    expected?: ISettleExpectedContent,
    windowsRetry?: IWindowsRetryOptions,
) {
    const platform = windowsRetry?.platform ?? process.platform;
    return withOriginalPathMutationLock(destination, async () => {
        if (platform === 'win32') {
            await recoverWindowsAtomicReplace(destination, { windowsRetry });
        }
        if (temp !== undefined && dirname(temp) === dirname(destination) && SIBLING_TEMP_NAME.test(basename(temp))) {
            if (holdsOnlyStagedCopy(temp, published)) {
                await retryOnWindowsTransientLock(() => rm(temp, { force: true }), windowsRetry);
            } else {
                await moveFileToMissingPath(temp, displacedPath(destination), { windowsRetry }).catch(async (error: unknown) => {
                    if (!isErrnoException(error) || error.code !== 'EEXIST') {
                        throw error;
                    }
                    // A move a crash cut short after its link left the displaced version at both names.
                    if (await isSameFile(displacedPath(destination), temp)) {
                        await retryOnWindowsTransientLock(() => rm(temp, { force: true }), windowsRetry);
                    } else {
                        await keepOriginalBeside(temp, destination, (keptPath) => rememberKeptOriginal(destination, keptPath));
                    }
                });
            }
        }
        const after = await fileWitness(destination);
        const renumberedContent =
            after !== null && renumbered(after, published) && expected !== undefined
                ? await Promise.all([pathContent(destination, expected.length), expected.witness()]).then(async ([found, stagedContent]) =>
                      found === stagedContent && (await fileWitness(destination)) === after ? found : null,
                  )
                : null;
        const installed = sameWitness(after, published) || renumberedContent !== null;
        await settleDisplacedOriginal(destination, baseline, installed, undefined, windowsRetry);
        const finalWitness = await fileWitness(destination);
        return renumberedContent !== null && finalWitness === after ? `${after} ${renumberedContent}` : finalWitness;
    });
}

const execFileAsync = promisify(execFile);

/**
 * Exchanges the staged copy with the PDF in one step through the native supervisor, so the PDF's path never goes missing;
 * the staging name then holds the version it displaced. Whether that happened is read from the staging name, whatever
 * the supervisor reported. False, with nothing moved, where it did not happen for any reason: the present sequence runs.
 */
async function exchangeIntoPlace(temp: string, destination: string) {
    const staged = metadataFact(statSync(temp, { bigint: true }));
    const supervisor = resolveNativeProcessSupervisorPath(import.meta.dirname);
    let outcome = 'the native process supervisor is missing';
    if (supervisor) {
        try {
            const { stdout } = await execFileAsync(supervisor, ['--exchange-paths', temp, destination], {
                maxBuffer: 4096,
                timeout: 30_000,
                windowsHide: true,
            });
            outcome = String(stdout).trim();
        } catch (error) {
            outcome = getErrorMessage(error);
        }
    }
    if (metadataFact(statSync(temp, { bigint: true })) !== staged) {
        return true;
    }
    logger.warn('Saving without an atomic exchange', { destination, outcome });
    return false;
}

class DestinationChanged extends Error {}

/**
 * Refuses publishing over an existing regular destination that this process cannot open for writing, without creating,
 * truncating, chmodding or retaining a handle. Absent paths stay admissible (for Save As, or Save's baseline check).
 */
export async function assertDestinationWritable(destination: string, options: { windowsRetry?: IWindowsRetryOptions | undefined } = {}) {
    assertNoSymlinkPathSegments(destination);
    if (!statOrNull(destination)?.isFile()) {
        return;
    }
    let handle: FileHandle;
    try {
        handle = await retryOnWindowsTransientLock(() => open(destination, constants.O_WRONLY), options.windowsRetry);
    } catch (error) {
        if (isMissing(error)) {
            return;
        }
        throw error;
    }
    await handle.close();
}

async function copyRevision(source: IPublishSource, absolutePath: string, target: string) {
    await copyNewFile(absolutePath, target);
    if (statSync(target).size !== source.length) {
        await truncate(target, source.length);
    }
}

/**
 * Publication to files on this computer. A destination's witness is ordinarily its metadata, so opening, checking, or
 * saving avoids reading the file on the common path. The bytes are copied beside the destination, and that copy's
 * metadata is the witness staged before the replace: a rename keeps it. Where a rename renumbers files (such as FAT32
 * under Windows), a fact that differs only in its file id falls back to reading the bytes for a content witness, and
 * the PDF's own metadata after the replace becomes the witness. A Save checks the destination against the baseline
 * inside `atomicReplace`, after which the replaced PDF is moved aside rather than deleted; bytes another program wrote
 * between that check and the move stay beside the PDF as "(original)". Save As replaces without a check. A PDF that no
 * longer has the staged witness after the replace was changed by another program: the save is refused with the
 * displaced original kept.
 */
export function createDesktopPublication(
    absolute: (storePath: string) => string,
    options: { windowsRetry?: IWindowsRetryOptions | undefined } = {},
): IPublicationPort {
    const windowsRetry = options.windowsRetry;
    return {
        witness: fileWitness,
        settle: (pending, baseline, expected) => settleInterruptedPublish(pending, baseline, expected, windowsRetry),
        source: async (destination) => destination,
        publish: (destination, source, expected, stage, reserve) =>
            withOriginalPathMutationLock(destination, async () => {
                await settleDisplacedOriginal(destination, expected, true, undefined, windowsRetry);
                assertNoSymlinkPathSegments(destination);
                const existing = statOrNull(destination);
                if (expected !== null && (!existing || !sameWitness(metadataFact(existing), expected))) {
                    return { status: 'conflict' };
                }
                const preDisplacementRetry: IWindowsRetryOptions = {
                    ...windowsRetry,
                    budget: createWindowsRetryBudget(windowsRetry),
                };
                if (existing?.isFile()) {
                    await assertDestinationWritable(destination, { windowsRetry: preDisplacementRetry });
                }
                const temp = makeSiblingTempPath(destination);
                // Named in the pending publish before it exists, so recovery after a crash removes it.
                await reserve?.(temp);
                let staged: string | undefined;
                let held: FileHandle | undefined;
                const release = async () => {
                    await held?.close().catch(() => undefined);
                    held = undefined;
                };
                try {
                    await copyRevision(source, absolute(source.path), temp);
                    staged = metadataFact(statSync(temp, { bigint: true }));
                    await stage(staged);
                    let checked: ICheckedDestination | undefined;
                    try {
                        await atomicReplace(
                            temp,
                            destination,
                            expected === null
                                ? {
                                      assertDestinationCurrent: () =>
                                          assertDestinationWritable(destination, { windowsRetry: preDisplacementRetry }),
                                      windowsRetry: preDisplacementRetry,
                                  }
                                : {
                                      destinationBackupPath: displacedPath(destination),
                                      exchange: exchangeIntoPlace,
                                      windowsRetry: preDisplacementRetry,
                                      assertDestinationCurrent: async () => {
                                          // Opened before the check reads the metadata, so the bytes of the file it accepts stay
                                          // readable after a rename that renumbers it. A handle on any other file, or none, proves
                                          // nothing by bytes.
                                          await release();
                                          held = await open(destination, 'r').catch(() => undefined);
                                          const before = statOrNull(destination);
                                          const fact = before ? metadataFact(before) : undefined;
                                          if (!fact || !sameWitness(fact, expected)) {
                                              throw new DestinationChanged();
                                          }
                                          const opened = await held?.stat({ bigint: true }).catch(() => undefined);
                                          if (!opened || metadataFact(opened) !== fact) {
                                              await release();
                                          }
                                          await assertDestinationWritable(destination, { windowsRetry: preDisplacementRetry });
                                          const accepted = held;
                                          checked = { fact, content: accepted && ((size) => handleContent(accepted, size)), release };
                                      },
                                  },
                        );
                    } catch (error) {
                        if (error instanceof DestinationChanged) {
                            return { status: 'conflict' };
                        }
                        throw error;
                    }
                    // The PDF holds the staged copy when it has its metadata, or after a rename that renumbered it, its bytes
                    // while the destination still has that exact metadata (so a concurrent append cannot slip past a prefix hash).
                    const after = await fileWitness(destination);
                    const installed =
                        after !== null &&
                        (after === staged ||
                            (renumbered(after, staged) &&
                                (await Promise.all([
                                    pathContent(destination, source.length),
                                    contentWitness(source.length, (offset, length) => source.file.readAt(offset, length)),
                                ]).then(
                                    async ([found, published]) => found === published && (await fileWitness(destination)) === after,
                                    () => false,
                                ))));
                    const keptOriginal = await settleDisplacedOriginal(destination, expected, installed, checked, windowsRetry);
                    const kept = keptOriginal === undefined ? {} : { keptOriginal };
                    // The new baseline is the PDF's own metadata, which a renumbering rename changed from the staged copy's.
                    return installed ? { status: 'published', witness: after, ...kept } : { status: 'conflict', ...kept };
                } finally {
                    await release();
                    // A displaced version left at the staging name stays for `settleInterruptedPublish`.
                    try {
                        if (holdsOnlyStagedCopy(temp, staged)) {
                            await retryOnWindowsTransientLock(() => rm(temp, { force: true }), windowsRetry).catch(() => undefined);
                        }
                    } catch {
                        // Never mask a primary publish error when inspecting or removing the staging file fails.
                    }
                }
            }),
    };
}
