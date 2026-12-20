import { readdir, readFile } from 'node:fs/promises';
import { join, relative, sep } from 'node:path';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import { workspaceAnnotationRecoverySchema } from '@contracts/workspaceCheckpoint';
import { decodeManifest, hasFile, isDirty, MANIFEST_NAME, STORE_ID_PATTERN, type IRevision } from '@document-store/manifest';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { readWorkspaceCheckpoints, type IUnreadableEntry } from '@document-store/workspaceCheckpoint';
import { RESULT_PREFIX, type TObservation } from '@scripts/release/roundtrip/contract';
import { digestOf, jsonDigest } from '@scripts/release/roundtrip/payloads';
import { childSandbox, isInside } from '@scripts/release/roundtrip/sandbox';

const { values } = parseArgs({ options: { mode: { type: 'string' } } });
const mode = v.parse(v.picklist(['inspect', 'recover']), values.mode);
const sandbox = childSandbox();
const port = createNodeStorePort(sandbox.storeRoot);

function external(path: string) {
    if (!isInside(sandbox.external, path)) {
        throw new Error('Non-private document reference');
    }
    return relative(sandbox.root, path).split(sep).join('/');
}

const settingsSchema = v.object({
    authorName: v.optional(v.string()),
    updateChannel: v.optional(v.string()),
    nativeRoundTripPreference: v.optional(v.object({ version: v.number(), enabled: v.boolean() })),
});
const recentSchema = v.object({ files: v.array(v.object({ originalPath: v.string() })) });
const draftSchema = v.object({ annotationRecovery: workspaceAnnotationRecoverySchema });
const files = await readdir(sandbox.userData);
const present = files.includes('settings.json');
const json = async (path: string): Promise<unknown> => JSON.parse(await readFile(path, 'utf8'));
// Inspection decodes the files without loading any mutating startup helpers.
const legacy =
    mode === 'recover'
        ? {
              store: await import('@electron/file-access/documentStore'),
              settings: await import('@electron/settings'),
              recent: await import('@electron/recentFiles'),
          }
        : null;
const settings = v.parse(
    settingsSchema,
    legacy ? await legacy.settings.loadSettings() : present ? await json(join(sandbox.userData, 'settings.json')) : {},
);
const recovery = legacy?.settings.consumeSettingsRecoveryNotice()?.reason ?? null;
const recent = legacy
    ? await legacy.recent.readRecentFilesData()
    : files.includes('recentFiles.json')
      ? v.parse(recentSchema, await json(join(sandbox.userData, 'recentFiles.json')))
      : { files: [] };

const removedDocuments = (await legacy?.store.collectStaleDocuments()) ?? 0;
const unreadable: IUnreadableEntry[] = [];
const checkpoints = await readWorkspaceCheckpoints(port, unreadable);
const ids = (await port.list('documents')).sort();
const referenced = [...checkpoints.values()].flatMap((item) => Object.values(item?.tabs ?? {}).map((tab) => tab.directory)).sort();
if (unreadable.length || referenced.some((id) => !ids.includes(id))) {
    throw new Error('Unreadable or dangling workspace checkpoint');
}
const documents: TObservation['documents'] = [];
for (const id of ids) {
    if (!STORE_ID_PATTERN.test(id)) {
        throw new Error('Invalid directory ID');
    }
    const dir = join(sandbox.storeRoot, 'documents', id);
    const prefixDigest = async (revision: IRevision) => {
        const bytes = await readFile(join(dir, revision.file));
        if (bytes.length < revision.length) {
            throw new Error('Short revision prefix');
        }
        return digestOf(bytes.subarray(0, revision.length));
    };
    const entry = await legacy?.store.reopenStoredDocument(id, { ownerWebContentsId: 9 });
    const manifest = entry?.doc.snapshot() ?? decodeManifest(await readFile(join(dir, MANIFEST_NAME)));
    const { destination, current, pendingPublish, unsettled } = manifest;
    if (!destination || !current || entry?.doc.state().damaged) {
        throw new Error('Missing or damaged document');
    }
    const path = external(destination);
    for (const record of [...(unsettled ?? []), ...(pendingPublish ? [pendingPublish] : [])]) {
        external(record.destination);
        if (record.temp !== undefined) {
            external(record.temp);
        }
    }
    const digest = await prefixDigest(current);
    if (legacy && entry && digestOf(await legacy.store.readOpenDocument(entry, 0, legacy.store.statOpenDocument(entry).size)) !== digest) {
        throw new Error('Reopened bytes differ from the committed prefix');
    }
    let drafts = null;
    if (manifest.drafts) {
        const data = entry ? entry.doc.state().drafts : await json(join(dir, manifest.drafts));
        const { annotationRecovery: draft } = v.parse(draftSchema, data);
        if (
            draft.workingByteRevision !== String(current.id) ||
            !draft.workingCopyRef ||
            !isInside(dir, draft.workingCopyRef) ||
            (entry && draft.workingCopyRef !== entry.ref) ||
            !draft.payload
        ) {
            throw new Error('Draft is not bound to this working revision');
        }
        drafts = jsonDigest(draft.payload);
    }
    documents.push({
        id,
        current: digest,
        revision: current.id,
        drafts,
        dirty: entry?.doc.state().dirty ?? isDirty(manifest),
        destination: path,
        destinationDigest: digestOf(await readFile(destination)),
        history: await Promise.all(manifest.history.filter(hasFile).map(async (rev) => ({ id: rev.id, digest: await prefixDigest(rev) }))),
        pendingPublish: !!pendingPublish,
        unsettled: unsettled?.length ?? 0,
    });
}
await legacy?.store.settleOpenDocuments();
const result: TObservation = {
    version: 1,
    reader: 'legacy',
    mode,
    documents,
    checkpoints: referenced,
    removedDocuments,
    recentFiles: recent.files.map((file) => external(file.originalPath)),
    settings: {
        present,
        recovery,
        author: settings.authorName === 'Round Trip',
        nightly: settings.updateChannel === 'nightly',
        extension: settings.nativeRoundTripPreference?.version === 1 && settings.nativeRoundTripPreference.enabled,
    },
};
process.stdout.write(`\n${RESULT_PREFIX}${JSON.stringify(result)}\n`);
