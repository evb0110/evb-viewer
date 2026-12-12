import { readdirSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import * as v from 'valibot';
import { isRecord } from '@contracts/runtimeGuards';
import { decodeManifest, isDirty } from '@document-store/documentDirectory';
import { electronAppTempDirPath } from '@scripts/electron-run/electronRunSessionPaths';

/** A session's document store keeps one checkpoint per window under `workspaces/`. */
export function workspaceCheckpointDirectory(name: string) {
    return join(electronAppTempDirPath(name), 'document-store', 'workspaces');
}

/** The checkpoint file of the window `windowId` in a session; a test writes one to stand for a window's workspace. */
export function workspaceCrashCheckpointPath(name: string, windowId = 'automation-window') {
    return join(workspaceCheckpointDirectory(name), `${windowId}.json`);
}

function listWorkspaceRecoveryRecordPaths(name: string) {
    const directory = workspaceCheckpointDirectory(name);
    try {
        return readdirSync(directory)
            .filter((entry) => entry.endsWith('.json'))
            .map((entry) => join(directory, entry));
    } catch {
        return [];
    }
}

const storedTabEntrySchema = v.looseObject({
    directory: v.exactOptional(v.string()),
});

const storedCheckpointTabSchema = v.looseObject({
    tabId: v.exactOptional(v.string()),
});

const storedCheckpointSchema = v.looseObject({
    capturedAt: v.exactOptional(v.number()),
    tabs: v.exactOptional(v.array(storedCheckpointTabSchema)),
});

const storedRecordSchema = v.looseObject({
    tabs: v.exactOptional(v.record(v.string(), storedTabEntrySchema)),
    layout: v.exactOptional(
        v.looseObject({
            checkpoint: v.exactOptional(storedCheckpointSchema),
        }),
    ),
});

type TStoredRecord = v.InferOutput<typeof storedRecordSchema>;

const draftsRecoverySchema = v.looseObject({
    annotationRecovery: v.optional(
        v.looseObject({
            artifactId: v.optional(v.string()),
        }),
    ),
});

/**
 * Each tab as the app restores it: whether it holds unsaved work and its unsaved annotations come from its document's
 * manifest and drafts, which the checkpoint names but does not copy.
 */
function withDocumentState(name: string, stored: TStoredRecord) {
    const documents = join(electronAppTempDirPath(name), 'document-store', 'documents');
    const checkpoint = stored.layout?.checkpoint;
    return (
        checkpoint && {
            ...checkpoint,
            tabs: (checkpoint.tabs ?? []).map((tab) => {
                const directory = tab.tabId === undefined ? undefined : stored.tabs?.[tab.tabId]?.directory;
                try {
                    if (directory === undefined) {
                        return { ...tab, isDirty: false };
                    }
                    const manifest = decodeManifest(readFileSync(join(documents, directory, 'manifest.json')));
                    let drafts: unknown;
                    if (manifest.drafts !== undefined) {
                        const parsedDrafts: unknown = JSON.parse(readFileSync(join(documents, directory, manifest.drafts), 'utf8'));
                        drafts = isRecord(parsedDrafts) ? parsedDrafts.annotationRecovery : undefined;
                    }
                    return { ...tab, isDirty: isDirty(manifest), ...(drafts === undefined ? {} : { annotationRecovery: drafts }) };
                } catch {
                    return { ...tab, isDirty: false };
                }
            }),
        }
    );
}

/** The renderer checkpoint of each window that has a workspace to restore, with its tabs' document state, newest first. */
export function readWorkspaceRecoveryRecords<T extends { checkpoint?: { capturedAt?: number } }>(name: string): T[] {
    return listWorkspaceRecoveryRecordPaths(name)
        .flatMap((path) => {
            try {
                const raw: unknown = JSON.parse(readFileSync(path, 'utf8'));
                const checkpoint = withDocumentState(name, v.parse(storedRecordSchema, raw));
                if (!checkpoint) {
                    return [];
                }
                const record: { checkpoint?: { capturedAt?: number } } = { checkpoint };
                return [record as T];
            } catch {
                return [];
            }
        })
        .sort((left, right) => (right.checkpoint?.capturedAt ?? 0) - (left.checkpoint?.capturedAt ?? 0));
}

export function hasWorkspaceCrashCheckpoint(name: string) {
    return listWorkspaceRecoveryRecordPaths(name).length > 0;
}

export function clearAutomationWorkspaceCrashCheckpoint(name: string) {
    const hadRecords = hasWorkspaceCrashCheckpoint(name);
    rmSync(workspaceCheckpointDirectory(name), {
        force: true,
        recursive: true,
    });
    return hadRecords;
}

/**
 * The unsaved annotations a checkpoint's `artifactId` names, as JSON, once the document's drafts hold them durably;
 * `null` before. They live with the document the tab shows, not in the checkpoint.
 */
export function readAnnotationRecoveryDraft(name: string, artifactId: string) {
    const documents = join(electronAppTempDirPath(name), 'document-store', 'documents');
    let directories: string[];
    try {
        directories = readdirSync(documents);
    } catch {
        return null;
    }
    for (const directory of directories) {
        let entries: string[];
        try {
            entries = readdirSync(join(documents, directory));
        } catch {
            continue;
        }
        for (const entry of entries.filter((file) => file.startsWith('drafts-') && file.endsWith('.json'))) {
            try {
                const rawDrafts: unknown = JSON.parse(readFileSync(join(documents, directory, entry), 'utf8'));
                const drafts = v.parse(draftsRecoverySchema, rawDrafts);
                if (drafts.annotationRecovery?.artifactId === artifactId) {
                    return JSON.stringify(drafts.annotationRecovery);
                }
            } catch {
                // A drafts file being replaced; the next look finds its successor.
            }
        }
    }
    return null;
}
