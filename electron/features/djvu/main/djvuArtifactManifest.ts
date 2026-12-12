import { DJVU_ENGINE_REVISION } from '@contracts/djvuEngine';
import { getErrorMessage } from '@electron/utils/error';
import { createHash, randomUUID } from 'node:crypto';
import type { Stats } from 'node:fs';
import { chmod, lstat, mkdir, readFile, readdir, rename, rm, stat, statfs, writeFile } from 'node:fs/promises';
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { hashFileSha256 } from '@electron/utils/hashFileSha256';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { getDjvuIndirectComponentPaths } from '@electron/features/djvu/main/metadata';
import { getPdfImageCombineHostWasmIdentity } from '@node-runtime/pdfImageCombineHostWasmRunner';
import * as v from 'valibot';

const __dirname = dirname(fileURLToPath(import.meta.url));

const djvuArtifactRangeSchema = v.pipe(
    v.object({
        startPage: v.number(),
        endPage: v.number(),
        outputPath: v.string(),
        status: v.picklist(['pending', 'running', 'verified', 'failed']),
        size: v.optional(v.unknown()),
        sha256: v.optional(v.unknown()),
        accountedSize: v.optional(v.unknown()),
        error: v.optional(v.unknown()),
    }),
    v.check((range) => Number.isSafeInteger(range.startPage) && Number.isSafeInteger(range.endPage)),
    v.transform((range) => ({
        startPage: range.startPage,
        endPage: range.endPage,
        outputPath: range.outputPath,
        status: range.status,
        ...(typeof range.size === 'number' ? { size: range.size } : {}),
        ...(typeof range.sha256 === 'string' ? { sha256: range.sha256 } : {}),
        ...(typeof range.accountedSize === 'number' && Number.isSafeInteger(range.accountedSize) && range.accountedSize > 0
            ? { accountedSize: range.accountedSize }
            : {}),
        ...(typeof range.error === 'string' ? { error: range.error } : {}),
    })),
);
type IDjvuArtifactRange = v.InferOutput<typeof djvuArtifactRangeSchema>;
type TDjvuArtifactRangeUpdate = {
    [TKey in keyof IDjvuArtifactRange]?: IDjvuArtifactRange[TKey] | undefined;
};

interface IDjvuFileStats {
    size: bigint;
    mtimeNs: bigint;
    ctimeNs: bigint;
    dev: bigint;
    ino: bigint;
}

export interface IDjvuSourceIdentity extends IDjvuFileStats {
    /** The document's bytes, an indirect document's component files included. */
    sourceSha256: string;
    /** An indirect document's component files, which its pages are read from. */
    components: ReadonlyArray<IDjvuFileStats & { path: string }>;
}

const djvuArtifactManifestSchema = v.object({
    version: v.literal(2),
    fingerprint: v.string(),
    sourcePath: v.string(),
    sourceSha256: v.string(),
    createdAtMs: v.number(),
    updatedAtMs: v.number(),
    ranges: v.array(djvuArtifactRangeSchema),
});
type IDjvuArtifactManifest = v.InferOutput<typeof djvuArtifactManifestSchema>;

export interface IDjvuArtifactJob {
    directory: string;
    manifestPath: string;
    manifest: IDjvuArtifactManifest;
    sourceIdentity: IDjvuSourceIdentity;
    maxTotalBytes: number;
    close(): Promise<void>;
    cleanup?(): Promise<void>;
    updateRange(
        index: number,
        update: TDjvuArtifactRangeUpdate,
        verification?: { additionalArtifacts?: readonly IDjvuArtifactVerification[] },
    ): Promise<void>;
}

interface IDjvuArtifactVerification {
    path: string;
    size: number;
    sha256: string;
}

class DjvuDiskQuotaError extends Error {
    readonly subsystem = 'djvu';

    constructor(message: string) {
        super(`DjVu disk quota exceeded: ${message}`);
        this.name = 'DjvuDiskQuotaError';
    }
}

const STALE_JOB_MS = 7 * 24 * 60 * 60 * 1_000;
const DJVU_ARTIFACT_FREE_SPACE_RESERVE_BYTES = 128 * 1024 * 1024;
// The walk also sizes the in-progress conversion output, so it cannot be replaced by the
// manifest's verified-artifact totals; poll rarely enough to stay off the conversion's I/O path.
const DJVU_QUOTA_MONITOR_INTERVAL_MS = 2_000;
const activeFingerprintTails = new Map<string, Promise<void>>();

async function ensureJobRoot() {
    const jobRoot = join(getAppTempDir(), 'djvu-artifact-jobs');
    await mkdir(jobRoot, {
        mode: 0o700,
        recursive: true,
    });
    const info = await lstat(jobRoot);
    if (info.isSymbolicLink() || !info.isDirectory()) {
        throw new Error(`DjVu artifact root must be a private directory: ${jobRoot}`);
    }
    if (typeof process.getuid === 'function' && info.uid !== process.getuid()) {
        throw new Error(`DjVu artifact root is not owned by the current user: ${jobRoot}`);
    }
    await chmod(jobRoot, 0o700);
    return jobRoot;
}

function isPathInside(path: string, parent: string) {
    const pathRelativeToParent = relative(resolve(parent), resolve(path));
    return pathRelativeToParent.length > 0 && !pathRelativeToParent.startsWith('..') && !isAbsolute(pathRelativeToParent);
}

async function measurePathBytes(path: string): Promise<number> {
    const info = await lstat(path).catch(() => null);
    if (!info) {
        return 0;
    }
    if (!info.isDirectory()) {
        return info.size;
    }
    const entries = await readdir(path, { withFileTypes: true });
    const sizes = await Promise.all(entries.map((entry) => measurePathBytes(join(path, entry.name))));
    return sizes.reduce((total, size) => total + size, 0);
}

function withoutNestedPaths(paths: readonly string[]) {
    const normalized = [...new Set(paths.map((path) => resolve(path)))];
    return normalized.filter((path) => !normalized.some((candidate) => candidate !== path && isPathInside(path, candidate)));
}

export async function createDjvuDiskQuotaMonitor(options: {
    paths: readonly string[];
    fileSystemPath: string;
    /** Optional fixed test/job ceiling. Production callers use free space minus the reserve. */
    maxTotalBytes?: number;
    signal?: AbortSignal;
    intervalMs?: number;
    freeSpaceReserveBytes?: number;
    readAvailableBytesForTests?: () => Promise<number>;
}) {
    const controller = new AbortController();
    const signal = options.signal ? AbortSignal.any([options.signal, controller.signal]) : controller.signal;
    const monitoredPaths = withoutNestedPaths(options.paths);
    const reserveBytes = options.freeSpaceReserveBytes ?? DJVU_ARTIFACT_FREE_SPACE_RESERVE_BYTES;
    let failure: DjvuDiskQuotaError | null = null;
    let inFlight: Promise<void> | null = null;
    let stopped = false;

    const performCheck = async () => {
        if (failure) {
            throw failure;
        }
        const [sizes, availableBytes] = await Promise.all([
            Promise.all(monitoredPaths.map(measurePathBytes)),
            options.readAvailableBytesForTests?.() ??
                statfs(options.fileSystemPath).then((fileSystem) => Number(fileSystem.bavail) * Number(fileSystem.bsize)),
        ]);
        const totalBytes = sizes.reduce((total, size) => total + size, 0);
        if (!Number.isFinite(availableBytes) || availableBytes <= reserveBytes) {
            throw new DjvuDiskQuotaError(`temporary storage has ${availableBytes} bytes available; ${reserveBytes} bytes must remain free`);
        }
        const availableCeiling = Math.max(0, availableBytes - reserveBytes);
        const maxTotalBytes = Math.min(options.maxTotalBytes ?? availableCeiling, availableCeiling);
        if (totalBytes > maxTotalBytes) {
            throw new DjvuDiskQuotaError(`artifacts use ${totalBytes} bytes, above the ${maxTotalBytes}-byte ceiling`);
        }
    };
    const checkNow = async () => {
        if (failure) {
            throw failure;
        }
        inFlight ??= performCheck()
            .catch((error: unknown) => {
                failure = error instanceof DjvuDiskQuotaError ? error : new DjvuDiskQuotaError(getErrorMessage(error));
                if (!controller.signal.aborted) {
                    controller.abort(failure);
                }
                throw failure;
            })
            .finally(() => {
                inFlight = null;
            });
        return inFlight;
    };

    await checkNow();
    const timer = setInterval(() => {
        if (stopped || signal.aborted) {
            return;
        }
        void checkNow().catch(() => undefined);
    }, options.intervalMs ?? DJVU_QUOTA_MONITOR_INTERVAL_MS);
    timer.unref();

    return {
        signal,
        checkNow,
        cancel: (reason: unknown) => controller.abort(reason),
        get failure() {
            return failure;
        },
        async stop() {
            stopped = true;
            clearInterval(timer);
            await inFlight?.catch(() => undefined);
        },
    };
}

// Windows input aliases change ctime without changing bytes. File identity,
// size and write time detect replacement/writes; resume still hashes the bytes.
// Unix keeps its previous change-time check, since its tools need no aliases.
function sourceStatsMatch(left: IDjvuFileStats, right: IDjvuFileStats) {
    return (
        left.size === right.size &&
        left.mtimeNs === right.mtimeNs &&
        left.dev === right.dev &&
        left.ino === right.ino &&
        (process.platform === 'win32' || left.ctimeNs === right.ctimeNs)
    );
}

export async function assertDjvuSourceIdentity(sourcePath: string, identity: IDjvuSourceIdentity, signal?: AbortSignal) {
    signal?.throwIfAborted();
    const source = await stat(sourcePath, { bigint: true });
    const components = await Promise.all(identity.components.map((component) => stat(component.path, { bigint: true })));
    if (
        !sourceStatsMatch(identity, source) ||
        identity.components.some((component, index) => !sourceStatsMatch(component, components[index]!))
    ) {
        throw new Error('DjVu source changed while a checkpoint export was in progress');
    }
}

async function captureFileIdentity(path: string, signal?: AbortSignal) {
    signal?.throwIfAborted();
    const before = await stat(path, { bigint: true });
    const sha256 = await hashFileSha256(path, signal);
    const after = await stat(path, { bigint: true });
    const stats = {
        size: after.size,
        mtimeNs: after.mtimeNs,
        ctimeNs: after.ctimeNs,
        dev: after.dev,
        ino: after.ino,
    } satisfies IDjvuFileStats;
    if (!sourceStatsMatch(before, stats)) {
        throw new Error('DjVu source changed while its resume fingerprint was being computed');
    }
    return {
        sha256,
        stats,
    };
}

// An indirect document's index names its pages' files; an edit to a page or a
// shared dictionary changes the document, so each joins the fingerprint.
async function captureDjvuSourceIdentity(sourcePath: string, signal?: AbortSignal): Promise<IDjvuSourceIdentity> {
    const source = await captureFileIdentity(sourcePath, signal);
    const componentPaths = await getDjvuIndirectComponentPaths(sourcePath, signal ? { signal } : {});
    const components: Array<Awaited<ReturnType<typeof captureFileIdentity>> & { path: string }> = [];
    for (const path of componentPaths) {
        components.push({
            path,
            ...(await captureFileIdentity(path, signal)),
        });
    }
    return {
        sourceSha256:
            components.length === 0
                ? source.sha256
                : createHash('sha256')
                      .update(
                          JSON.stringify([
                              source.sha256,
                              ...components.map((component) => [relative(resolve(sourcePath, '..'), component.path), component.sha256]),
                          ]),
                      )
                      .digest('hex'),
        ...source.stats,
        components: components.map((component) => ({
            path: component.path,
            ...component.stats,
        })),
    };
}

/**
 * Exports still reading a job directory after closing its job. A directory
 * goes only when its last consumer lets go, under its fingerprint lock, so it
 * never disappears beneath an export that opened it.
 */
const artifactDirectoryConsumers = new Map<string, number>();
/**
 * Directories whose removal was requested by a completed consumer while another
 * consumer (e.g. an unproven terminating worker) was still holding a reference.
 */
const artifactDirectoryRemoveOnLastRelease = new Set<string>();

export async function releaseDjvuArtifactConsumer(directory: string, options: { remove: boolean }) {
    const releaseFingerprintLock = await acquireFingerprintLock(basename(directory));
    try {
        const remaining = (artifactDirectoryConsumers.get(directory) ?? 1) - 1;
        if (remaining > 0) {
            artifactDirectoryConsumers.set(directory, remaining);
            if (options.remove) {
                artifactDirectoryRemoveOnLastRelease.add(directory);
            }
            return;
        }
        artifactDirectoryConsumers.delete(directory);
        const shouldRemove = options.remove || artifactDirectoryRemoveOnLastRelease.delete(directory);
        if (shouldRemove) {
            await rm(directory, {
                force: true,
                recursive: true,
            }).catch(() => undefined);
        }
    } finally {
        releaseFingerprintLock();
    }
}

async function acquireFingerprintLock(fingerprint: string) {
    const previous = activeFingerprintTails.get(fingerprint) ?? Promise.resolve();
    const gate = Promise.withResolvers<undefined>();
    const tail = previous.catch(() => undefined).then(() => gate.promise);
    activeFingerprintTails.set(fingerprint, tail);
    await previous.catch(() => undefined);
    let released = false;
    return () => {
        if (released) {
            return;
        }
        released = true;
        gate.resolve(undefined);
        if (activeFingerprintTails.get(fingerprint) === tail) {
            activeFingerprintTails.delete(fingerprint);
        }
    };
}

async function writeManifest(path: string, manifest: IDjvuArtifactManifest) {
    const tempPath = `${path}.${process.pid}.${randomUUID()}.tmp`;
    try {
        await writeFile(tempPath, JSON.stringify(manifest), 'utf8');
        await rename(tempPath, path);
    } finally {
        await rm(tempPath, { force: true }).catch(() => undefined);
    }
}

async function reconcileCachedArtifactRange(range: IDjvuArtifactRange, signal?: AbortSignal) {
    if (range.status === 'running') {
        range.status = 'pending';
        return;
    }
    if (range.status !== 'verified') {
        return;
    }
    const artifact = await stat(range.outputPath).catch(() => null);
    const hasExpectedSize = artifact !== null && artifact.size > 0 && artifact.size === range.size;
    const digest = hasExpectedSize && range.sha256 ? await hashFileSha256(range.outputPath, signal).catch(() => null) : null;
    if (hasExpectedSize && digest === range.sha256) {
        return;
    }
    range.status = 'pending';
    delete range.size;
    delete range.sha256;
    delete range.accountedSize;
}

export async function openDjvuArtifactJob(
    sourcePath: string,
    pageRanges: ReadonlyArray<{
        startPage: number;
        endPage: number;
    }>,
    options: {
        subsample?: number;
        artifactKind?: 'pdf-range' | 'compact-page';
        qualityPreset?: string;
        outputExtension?: '.pdf' | '.json';
        maxTotalBytesForTests?: number;
        signal?: AbortSignal;
        sourceIdentity?: IDjvuSourceIdentity;
        /** Counts the caller as a consumer until releaseDjvuArtifactConsumer. */
        consumer?: boolean;
    },
): Promise<IDjvuArtifactJob> {
    const sourceIdentity = options.sourceIdentity ?? (await captureDjvuSourceIdentity(sourcePath, options.signal));
    await assertDjvuSourceIdentity(sourcePath, sourceIdentity, options.signal);
    const { sourceSha256 } = sourceIdentity;
    const fingerprint = createHash('sha256')
        .update(
            JSON.stringify({
                sourcePath,
                sourceSha256,
                subsample: options.subsample ?? 1,
                artifactKind: options.artifactKind ?? 'pdf-range',
                qualityPreset: options.qualityPreset ?? '',
                pageRanges,
                recipe: {
                    // Bump when TypeScript compact representation/fidelity semantics change.
                    // 3: DjVuLibre 3.5.30 WASM runtime replaces platform-specific native binaries.
                    // 4: Host-I/O pdf-image-combine WASM engine replaces native CLI binary.
                    // 5: Derive DjVuLibre revision from shared DJVU_ENGINE_REVISION (3.5.30-r2).
                    version: 5,
                    djvulibre: `evb-djvulibre-${DJVU_ENGINE_REVISION}`,
                    imageCombine:
                        options.artifactKind === 'compact-page'
                            ? getPdfImageCombineHostWasmIdentity({
                                  currentDir: __dirname,
                                  isPackaged: __dirname.includes('app.asar'),
                              })
                            : null,
                },
            }),
        )
        .digest('hex');
    const jobRoot = await ensureJobRoot();
    const releaseFingerprintLock = await acquireFingerprintLock(fingerprint);
    const directory = join(jobRoot, fingerprint);
    const manifestPath = join(directory, 'manifest.json');
    const outputExtension = options.outputExtension ?? '.pdf';
    if (options.consumer) {
        artifactDirectoryRemoveOnLastRelease.delete(directory);
        artifactDirectoryConsumers.set(directory, (artifactDirectoryConsumers.get(directory) ?? 0) + 1);
    }
    try {
        await mkdir(directory, { recursive: true });
        const fileSystem = await statfs(directory).catch(() => null);
        const availableBytes = fileSystem ? Number(fileSystem.bavail) * Number(fileSystem.bsize) : Number.POSITIVE_INFINITY;
        if (availableBytes <= DJVU_ARTIFACT_FREE_SPACE_RESERVE_BYTES) {
            throw new Error('Not enough free temporary disk space for DjVu artifact conversion');
        }
        const maxTotalBytes = Math.min(
            availableBytes - DJVU_ARTIFACT_FREE_SPACE_RESERVE_BYTES,
            options.maxTotalBytesForTests ?? Number.POSITIVE_INFINITY,
        );
        const rangeOutputPath = (range: { startPage: number; endPage: number }) =>
            join(directory, `pages-${range.startPage}-${range.endPage}${outputExtension}`);
        const existingManifest = await readFile(manifestPath, 'utf8')
            .then((value) => {
                const parsed = v.safeParse(djvuArtifactManifestSchema, JSON.parse(value), { abortEarly: true });
                return parsed.success ? parsed.output : null;
            })
            .catch(() => null);
        const reusableManifest =
            existingManifest &&
            existingManifest.fingerprint === fingerprint &&
            existingManifest.sourcePath === sourcePath &&
            existingManifest.sourceSha256 === sourceSha256 &&
            existingManifest.ranges.length === pageRanges.length &&
            existingManifest.ranges.every((range, index) => {
                const requested = pageRanges[index];
                return (
                    requested &&
                    range.startPage === requested.startPage &&
                    range.endPage === requested.endPage &&
                    range.outputPath === rangeOutputPath(requested)
                );
            })
                ? existingManifest
                : null;
        const now = Date.now();
        const manifest: IDjvuArtifactManifest = reusableManifest ?? {
            version: 2,
            fingerprint,
            sourcePath,
            sourceSha256,
            createdAtMs: now,
            updatedAtMs: now,
            ranges: pageRanges.map((range) => ({
                ...range,
                outputPath: rangeOutputPath(range),
                status: 'pending',
            })),
        };
        if (reusableManifest) {
            for (const range of manifest.ranges) {
                await reconcileCachedArtifactRange(range, options.signal);
            }
            manifest.updatedAtMs = Date.now();
        }
        await writeManifest(manifestPath, manifest);
        let writeChain = Promise.resolve();
        let closed = false;
        const close = async () => {
            if (closed) {
                return;
            }
            closed = true;
            try {
                await writeChain;
            } finally {
                releaseFingerprintLock();
            }
        };
        return {
            directory,
            manifestPath,
            manifest,
            sourceIdentity,
            maxTotalBytes,
            close,
            async cleanup() {
                try {
                    await writeChain;
                    await rm(directory, {
                        force: true,
                        recursive: true,
                    });
                } finally {
                    await close();
                }
            },
            async updateRange(index, update, verification) {
                const operation = writeChain
                    .catch(() => undefined)
                    .then(async () => {
                        const range = manifest.ranges[index];
                        if (!range) {
                            throw new Error(`Unknown DjVu artifact range ${index}`);
                        }
                        if (update.status === 'verified') {
                            const additionalArtifacts = verification?.additionalArtifacts ?? [];
                            const allPaths = [range.outputPath, ...additionalArtifacts.map((artifact) => artifact.path)];
                            if (new Set(allPaths.map((path) => resolve(path))).size !== allPaths.length) {
                                throw new Error('DjVu artifact verification contains duplicate paths');
                            }
                            if (additionalArtifacts.some((artifact) => !isPathInside(artifact.path, directory))) {
                                throw new Error('DjVu artifact verification contains a path outside its job directory');
                            }

                            const verifiedArtifacts: IDjvuArtifactVerification[] = [];
                            for (const path of allPaths) {
                                const beforeHash = await stat(path);
                                if (!beforeHash.isFile() || beforeHash.size <= 0) {
                                    throw new Error(`DjVu artifact is empty or not a regular file: ${path}`);
                                }
                                const sha256 = await hashFileSha256(path);
                                const afterHash = await stat(path);
                                if (
                                    !afterHash.isFile() ||
                                    afterHash.size !== beforeHash.size ||
                                    afterHash.mtimeMs !== beforeHash.mtimeMs ||
                                    afterHash.ctimeMs !== beforeHash.ctimeMs
                                ) {
                                    throw new Error(`DjVu artifact changed while it was being verified: ${path}`);
                                }
                                verifiedArtifacts.push({
                                    path,
                                    size: afterHash.size,
                                    sha256,
                                });
                            }
                            for (const [artifactIndex, expected] of additionalArtifacts.entries()) {
                                const actual = verifiedArtifacts[artifactIndex + 1];
                                if (
                                    !actual ||
                                    actual.path !== expected.path ||
                                    actual.size !== expected.size ||
                                    actual.sha256 !== expected.sha256
                                ) {
                                    throw new Error(`Compact DjVu artifact changed before checkpoint verification: ${expected.path}`);
                                }
                            }

                            const accountedSize = verifiedArtifacts.reduce((total, artifact) => total + artifact.size, 0);
                            const otherVerifiedBytes = manifest.ranges.reduce(
                                (total, candidate, candidateIndex) =>
                                    candidateIndex !== index && candidate.status === 'verified'
                                        ? total + (candidate.accountedSize ?? candidate.size ?? 0)
                                        : total,
                                0,
                            );
                            if (otherVerifiedBytes + accountedSize > maxTotalBytes) {
                                await Promise.all(allPaths.map((path) => rm(path, { force: true }).catch(() => undefined)));
                                Object.assign(range, {
                                    status: 'failed',
                                    size: undefined,
                                    sha256: undefined,
                                    accountedSize: undefined,
                                    error: new DjvuDiskQuotaError(`artifacts exceed the ${maxTotalBytes}-byte ceiling`).message,
                                });
                                manifest.updatedAtMs = Date.now();
                                await writeManifest(manifestPath, manifest);
                                throw new DjvuDiskQuotaError(`artifacts exceed the ${maxTotalBytes}-byte ceiling`);
                            }
                            const primaryArtifact = verifiedArtifacts[0]!;
                            Object.assign(range, update, {
                                size: primaryArtifact.size,
                                sha256: primaryArtifact.sha256,
                                accountedSize,
                            });
                        } else {
                            Object.assign(range, update);
                        }
                        manifest.updatedAtMs = Date.now();
                        await writeManifest(manifestPath, manifest);
                    });
                writeChain = operation.then(
                    () => undefined,
                    () => undefined,
                );
                await operation;
            },
        };
    } catch (error) {
        if (options.consumer) {
            const remaining = (artifactDirectoryConsumers.get(directory) ?? 1) - 1;
            if (remaining > 0) {
                artifactDirectoryConsumers.set(directory, remaining);
            } else {
                artifactDirectoryConsumers.delete(directory);
                artifactDirectoryRemoveOnLastRelease.delete(directory);
            }
        }
        releaseFingerprintLock();
        throw error;
    }
}

export async function pruneStaleDjvuArtifactJobs(now = Date.now()) {
    const { readdir } = await import('node:fs/promises');
    const jobRoot = await ensureJobRoot();
    const entries = await readdir(jobRoot, { withFileTypes: true }).catch(() => []);
    const jobDirectories = entries.filter((entry) => entry.isDirectory());
    const retained: Array<{
        directory: string;
        info: Stats | null;
    }> = [];
    const removeIfUnchanged = async (entry: (typeof retained)[number]) => {
        const fingerprint = basename(entry.directory);
        // Claim the free lock synchronously; never queue behind an active job.
        if (artifactDirectoryConsumers.has(entry.directory) || activeFingerprintTails.has(fingerprint)) {
            return;
        }
        const release = await acquireFingerprintLock(fingerprint);
        try {
            if (artifactDirectoryConsumers.has(entry.directory)) {
                return;
            }
            const current = await stat(join(entry.directory, 'manifest.json')).catch(() => null);
            if (
                current?.ino !== entry.info?.ino ||
                current?.size !== entry.info?.size ||
                current?.mtimeMs !== entry.info?.mtimeMs ||
                current?.ctimeMs !== entry.info?.ctimeMs
            ) {
                return;
            }
            await rm(entry.directory, {
                force: true,
                recursive: true,
            });
        } finally {
            release();
        }
    };
    await Promise.all(
        jobDirectories.map(async (entry) => {
            const directory = join(jobRoot, entry.name);
            if (artifactDirectoryConsumers.has(directory) || activeFingerprintTails.has(entry.name)) {
                return;
            }
            const info = await stat(join(directory, 'manifest.json')).catch(() => null);
            if (!info || now - info.mtimeMs > STALE_JOB_MS) {
                await removeIfUnchanged({
                    directory,
                    info,
                });
                return;
            }
            retained.push({
                directory,
                info,
            });
        }),
    );
    retained.sort((left, right) => right.info!.mtimeMs - left.info!.mtimeMs);
    await Promise.all(retained.slice(32).map(removeIfUnchanged));
}
