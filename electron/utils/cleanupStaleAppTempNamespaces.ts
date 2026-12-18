import { lstat, readFile, readdir, rm } from 'fs/promises';
import { join } from 'path';
import { tmpdir } from 'os';
import { APP_TEMP_DIR_NAME, getAppStateDir, getAppTempNamespaceDirectoryName, getAppTempUserId } from '@node-runtime/appTempNamespace';
import { DOCUMENTS_DIR } from '@document-store/documentDirectory';
import { isErrnoException } from '@contracts/runtimeGuards';
import {
    APP_TEMP_NAMESPACE_OWNER_FILE,
    SAFE_NAMESPACE_PATTERN,
    getAppTempDir,
    getAppTempDirPath,
    getRetiredAppTempDirPath,
} from '@electron/utils/appTempDir';
import { getManagedProcessRegistryDirectory, reapOrphanedManagedProcesses } from '@electron/native-tools/managedProcessRegistry';
import { OWN_PROFILE, isRecordedProcessRunning } from '@electron/utils/processIdentity';
import { MANAGED_SCRATCH_RECORD_FILE, sweepStaleManagedScratchTempDirs } from '@electron/utils/managedScratchTemp';
import { sweepStaleEngineCheckpoints } from '@electron/utils/engineCheckpoints';
import * as v from 'valibot';

// The startup owner of the profile namespaces: this profile's own scratch, and
// the namespaces of profiles that are gone, in the state folder and in the OS
// temp folder where releases before 2026-10 kept them. It depends on both the
// path owner and the scratch owner, which therefore never depend on it.
const APP_TEMP_NAMESPACE_STALE_MAX_AGE_MS = 24 * 60 * 60 * 1000;
const APP_TEMP_NAMESPACE_SCAN_LIMIT = 512;

const appTempNamespaceOwnerSchema = v.object({
    namespace: v.pipe(v.string(), v.regex(SAFE_NAMESPACE_PATTERN)),
    userDataPath: v.pipe(
        v.string(),
        v.check((path) => path.trim().length > 0),
    ),
    pid: v.pipe(v.number(), v.integer(), v.minValue(1)),
    // Absent from older versions; null when the owner could not read its own.
    startTime: v.optional(v.nullable(v.string())),
    startedAt: v.pipe(v.number(), v.finite(), v.minValue(0)),
});

type TAppTempNamespaceOwner = v.InferOutput<typeof appTempNamespaceOwnerSchema>;

// Only a checkpoint known to be absent lets the namespace go; a failed read keeps it.
async function hasWorkspaceRecoveryCheckpoint(owner: TAppTempNamespaceOwner) {
    return (
        (await readdir(join(owner.userDataPath, 'workspace-recovery')).then(
            (records) => records.some((name) => name.endsWith('.json')),
            (error: unknown) => !isErrnoException(error) || error.code !== 'ENOENT',
        )) ||
        lstat(join(owner.userDataPath, 'workspace-checkpoint.json')).then(
            () => true,
            (error: unknown) => !isErrnoException(error) || error.code !== 'ENOENT',
        )
    );
}

async function readAppTempNamespaceOwner(namespacePath: string) {
    try {
        const markerPath = join(namespacePath, APP_TEMP_NAMESPACE_OWNER_FILE);
        const markerStat = await lstat(markerPath);
        if (!markerStat.isFile() || markerStat.isSymbolicLink()) {
            return null;
        }
        return v.parse(appTempNamespaceOwnerSchema, JSON.parse(await readFile(markerPath, 'utf8')));
    } catch {
        return null;
    }
}

export interface ICleanupStaleAppTempNamespacesOptions {
    maxAgeMs?: number;
    maxEntries?: number;
}

export async function cleanupStaleAppTempNamespaces(options: ICleanupStaleAppTempNamespacesOptions = {}) {
    const { maxAgeMs = APP_TEMP_NAMESPACE_STALE_MAX_AGE_MS, maxEntries = APP_TEMP_NAMESPACE_SCAN_LIMIT } = options;
    // This profile's own scratch: the records of a run that ended go back.
    await sweepStaleManagedScratchTempDirs(getAppTempDir(), undefined, undefined, OWN_PROFILE);
    await sweepStaleEngineCheckpoints(getAppTempDir(), undefined, undefined, OWN_PROFILE);
    const currentNamespacePath = getAppTempDirPath();
    const entries = (
        await Promise.all(
            [...new Set([getAppStateDir(), tmpdir()])].map(async (baseDir) =>
                (await readdir(baseDir, { withFileTypes: true }).catch(() => [])).map((entry) => ({
                    baseDir,
                    entry,
                })),
            ),
        )
    ).flat();

    const namespacePrefix = `${APP_TEMP_DIR_NAME}-${getAppTempUserId()}-`;
    let removedCount = 0;
    const now = Date.now();
    const candidates = entries
        .filter((candidate) => candidate.entry.isDirectory() && candidate.entry.name.startsWith(namespacePrefix))
        .slice(0, maxEntries);
    for (const { baseDir, entry } of candidates) {
        const namespacePath = join(baseDir, entry.name);
        if (namespacePath === currentNamespacePath) {
            continue;
        }

        try {
            const namespaceStat = await lstat(namespacePath);
            if (!namespaceStat.isDirectory() || namespaceStat.isSymbolicLink()) {
                continue;
            }
            // This profile's previous release recorded its native children
            // here; they are reaped first, and one still unproven keeps it.
            if (namespacePath === getRetiredAppTempDirPath()) {
                await reapOrphanedManagedProcesses(namespacePath);
            }
            const owner = await readAppTempNamespaceOwner(namespacePath);
            // A marker is the ownership proof. Root mtime cannot tell us that
            // nested working-copy data is unused, so legacy or malformed roots
            // stay in place until an explicit profile-owned stop can verify and
            // reclaim them.
            if (!owner || getAppTempNamespaceDirectoryName(owner.namespace) !== entry.name) {
                continue;
            }
            const profile = namespacePath === getRetiredAppTempDirPath() ? OWN_PROFILE : owner.userDataPath;
            if (profile !== OWN_PROFILE && (await isRecordedProcessRunning(owner.pid, owner.startTime, profile))) {
                continue;
            }
            // Its export records go back first, whatever its age: one that
            // cannot be settled yet keeps the namespace, and the original it
            // names, for a later start. So does a document store, which can
            // hold unsaved work that only its own profile collects.
            await sweepStaleManagedScratchTempDirs(namespacePath, undefined, undefined, profile);
            await sweepStaleEngineCheckpoints(namespacePath, undefined, undefined, profile);
            const scopes = await readdir(namespacePath);
            if (
                (await readdir(getManagedProcessRegistryDirectory(namespacePath)).catch(() => [])).length > 0 ||
                (
                    await Promise.all(
                        scopes
                            .flatMap((scope) => [
                                join(namespacePath, scope, MANAGED_SCRATCH_RECORD_FILE),
                                join(namespacePath, scope, DOCUMENTS_DIR),
                            ])
                            .map((path) =>
                                lstat(path).then(
                                    () => true,
                                    () => false,
                                ),
                            ),
                    )
                ).includes(true)
            ) {
                continue;
            }
            if (await hasWorkspaceRecoveryCheckpoint(owner)) {
                continue;
            }
            const lastTouchedAt = Math.floor(Math.max(namespaceStat.mtimeMs, owner.startedAt));
            if (!Number.isFinite(lastTouchedAt) || now - lastTouchedAt < maxAgeMs) {
                continue;
            }
            await rm(namespacePath, {
                force: true,
                recursive: true,
            });
            removedCount += 1;
        } catch {
            // Another session may finish removing the namespace between the
            // directory scan and this cleanup attempt.
        }
    }
    return removedCount;
}
