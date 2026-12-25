import { app } from 'electron';
import { readFileSync } from 'node:fs';
import { readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import * as v from 'valibot';
import { isErrnoException } from '@contracts/runtimeGuards';
import { atomicReplace, makeSiblingTempPath, recoverWindowsAtomicReplace } from '@electron/utils/atomicReplace';
import { compareComparableVersions, normalizeVersion } from '@electron/updates/versionCompare';
import { createLogger } from '@electron/utils/createLogger';

const logger = createLogger('updates');

const UPDATE_HEALTH_MARKER_FILENAME = 'update-health.json';

const updateHealthMarkerSchema = v.object({
    version: v.literal(1),
    pendingVersion: v.string(),
    installRequestedAt: v.number(),
    startupAttempts: v.number(),
    startupMismatchReported: v.optional(v.boolean()),
});
export type TUpdateHealthMarker = v.InferOutput<typeof updateHealthMarkerSchema>;

export const UPDATE_STARTUP_FAILURE_THRESHOLD = 3;
export const UPDATE_SUPPRESSION_TTL_MS = 7 * 24 * 60 * 60 * 1000;

let markerMutation = Promise.resolve();

function runMarkerMutation<TResult>(action: () => Promise<TResult>) {
    const result = markerMutation.then(action, action);
    markerMutation = result.then(
        () => undefined,
        () => undefined,
    );
    return result;
}

function getMarkerPath(userDataDir = app.getPath('userData')) {
    return join(userDataDir, UPDATE_HEALTH_MARKER_FILENAME);
}

function parseMarkerContent(content: string): TUpdateHealthMarker | null {
    try {
        const parsed = v.safeParse(updateHealthMarkerSchema, JSON.parse(content) as unknown, { abortEarly: true });
        return parsed.success ? parsed.output : null;
    } catch {
        return null;
    }
}

export function readPendingUpdateMarkerSync(userDataDir: string): TUpdateHealthMarker | null {
    if (process.windowsStore === true) {
        return null;
    }
    try {
        return parseMarkerContent(readFileSync(getMarkerPath(userDataDir), 'utf-8'));
    } catch {
        return null;
    }
}

async function readMarker() {
    const markerPath = getMarkerPath();
    let content: string;
    try {
        content = await readFile(markerPath, 'utf-8');
    } catch (err) {
        if (process.platform === 'win32' && isErrnoException(err) && err.code === 'ENOENT') {
            try {
                if (!(await recoverWindowsAtomicReplace(markerPath))) {
                    return null;
                }
                content = await readFile(markerPath, 'utf-8');
            } catch {
                return null;
            }
        } else {
            return null;
        }
    }
    return parseMarkerContent(content);
}

async function writeMarker(marker: TUpdateHealthMarker) {
    const markerPath = getMarkerPath();
    const tempPath = makeSiblingTempPath(markerPath);
    await writeFile(tempPath, JSON.stringify(marker, null, 2), 'utf-8');
    await atomicReplace(tempPath, markerPath);
}

export async function markUpdateInstallPending(pendingVersion: string) {
    if (process.windowsStore === true) {
        return;
    }
    await runMarkerMutation(async () => {
        const existingMarker = await readMarker();
        if (existingMarker?.pendingVersion === pendingVersion) {
            if (existingMarker.startupMismatchReported === true) {
                await writeMarker({ ...existingMarker, startupMismatchReported: false });
            }
            return;
        }
        await writeMarker({
            version: 1,
            pendingVersion,
            installRequestedAt: Date.now(),
            startupAttempts: 0,
        });
    });
}

// A newer running build supersedes this attempt; it does not prove the requested build installed.
async function readCurrentMarker(currentVersion: string) {
    if (process.windowsStore === true) {
        return null;
    }
    const marker = await readMarker();
    if (marker && (compareComparableVersions(currentVersion, marker.pendingVersion) ?? 0) > 0) {
        await removeMarker();
        logger.info('Running version supersedes pending update marker', { pendingVersion: marker.pendingVersion, currentVersion });
        return null;
    }
    return marker;
}

export async function recordPendingUpdateStartup(currentVersion: string) {
    return runMarkerMutation(async () => {
        const marker = await readCurrentMarker(currentVersion);
        if (!marker) {
            return null;
        }
        const installationApplied = normalizeVersion(marker.pendingVersion) === normalizeVersion(currentVersion);
        const shouldReportMismatch = !installationApplied && marker.startupMismatchReported !== true;
        const updated = {
            ...marker,
            startupAttempts: marker.startupAttempts + 1,
            ...(!installationApplied ? { startupMismatchReported: true } : {}),
        };
        await writeMarker(updated);
        return { ...updated, installationApplied, shouldReportMismatch };
    });
}

async function removeMarker() {
    const markerPath = getMarkerPath();
    if (process.platform === 'win32') {
        await recoverWindowsAtomicReplace(markerPath);
    }
    await rm(markerPath, { force: true });
}

export async function markPendingUpdateHealthy(currentVersion: string) {
    return runMarkerMutation(async () => {
        const marker = await readCurrentMarker(currentVersion);
        if (!marker || normalizeVersion(marker.pendingVersion) !== normalizeVersion(currentVersion)) {
            return false;
        }
        await removeMarker();
        return true;
    });
}

export async function getSuppressedUpdateVersion(currentVersion: string) {
    return runMarkerMutation(async () => {
        const marker = await readCurrentMarker(currentVersion);
        if (
            !marker ||
            normalizeVersion(marker.pendingVersion) === normalizeVersion(currentVersion) ||
            marker.startupAttempts < UPDATE_STARTUP_FAILURE_THRESHOLD
        ) {
            return null;
        }
        if (Date.now() - marker.installRequestedAt >= UPDATE_SUPPRESSION_TTL_MS) {
            await removeMarker();
            return null;
        }
        return marker.pendingVersion;
    });
}
