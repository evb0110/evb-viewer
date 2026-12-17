import { app } from 'electron';
import { readFileSync } from 'node:fs';
import { readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import * as v from 'valibot';
import { isErrnoException } from '@contracts/runtimeGuards';
import { atomicReplace, makeSiblingTempPath, recoverWindowsAtomicReplace } from '@electron/utils/atomicReplace';
import { normalizeVersion } from '@electron/updates/versionCompare';

const UPDATE_HEALTH_MARKER_FILENAME = 'update-health.json';

const updateHealthMarkerSchema = v.object({
    version: v.literal(1),
    pendingVersion: v.string(),
    installRequestedAt: v.number(),
    startupAttempts: v.number(),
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
    await runMarkerMutation(async () => {
        const existingMarker = await readMarker();
        if (existingMarker?.pendingVersion === pendingVersion) {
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

export async function recordPendingUpdateStartup(currentVersion: string) {
    return runMarkerMutation(async () => {
        const marker = await readMarker();
        if (!marker) {
            return null;
        }
        const updated = {
            ...marker,
            startupAttempts: marker.startupAttempts + 1,
        };
        await writeMarker(updated);
        return {
            ...updated,
            installationApplied: normalizeVersion(marker.pendingVersion) === normalizeVersion(currentVersion),
        };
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
        const marker = await readMarker();
        if (!marker || normalizeVersion(marker.pendingVersion) !== normalizeVersion(currentVersion)) {
            return false;
        }
        await removeMarker();
        return true;
    });
}

export async function getSuppressedUpdateVersion(currentVersion: string) {
    return runMarkerMutation(async () => {
        const marker = await readMarker();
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
