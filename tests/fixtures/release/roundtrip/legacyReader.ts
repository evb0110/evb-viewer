import { readdir, readFile } from 'node:fs/promises';
import { join, relative, sep } from 'node:path';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import { requireDocumentRef } from '@contracts/documentRef';
import { decodeStoredWorkspaceCheckpoint, workspaceAnnotationRecoverySchema } from '@contracts/workspaceCheckpoint';
import { decodeManifest, hasFile, isDirty, MANIFEST_NAME, STORE_ID_PATTERN, type IRevision } from '@document-store/manifest';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { readWorkspaceCheckpoints, type IUnreadableEntry } from '@document-store/workspaceCheckpoint';
import { readerModeSchema, RESULT_PREFIX, type TObservation, type TObservedWork } from '@scripts/release/roundtrip/contract';
import { digestOf, jsonDigest } from '@scripts/release/roundtrip/payloads';
import { childSandbox, isInside } from '@scripts/release/roundtrip/sandbox';
import { SAVED } from '@scripts/release/roundtrip/work';

const { values } = parseArgs({ options: { mode: { type: 'string' } } });
const mode = v.parse(readerModeSchema, values.mode);
const sandbox = childSandbox();
// Who claims a document continues the window record that names it; both writers use window 7.
const stores = mode === 'claim' || mode === 'cancel';
const owner = stores ? 7 : 9;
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
const windowSchema = v.object({
    layout: v.nullable(v.object({ checkpoint: v.unknown() })),
    tabs: v.record(v.string(), v.object({ directory: v.string() })),
});
const draftSchema = v.object({ annotationRecovery: workspaceAnnotationRecoverySchema });
const files = await readdir(sandbox.userData);
const present = files.includes('settings.json');
const json = async (path: string): Promise<unknown> => JSON.parse(await readFile(path, 'utf8'));
// Inspection decodes the files without loading any mutating startup helpers.
const legacy =
    mode !== 'inspect' ? await import('../../../../desktop/scripts/old-reader/generated/app.mjs') : null;
const settings = v.parse(
    settingsSchema,
    legacy ? await legacy.settings.loadSettings() : present ? await json(join(sandbox.userData, 'settings.json')) : {},
);
const recovery = legacy?.settings.consumeSettingsRecoveryNotice()?.reason ?? null;
const recent = legacy
    ? await legacy.recentFiles.readRecentFilesData()
    : files.includes('recentFiles.json')
      ? v.parse(recentSchema, await json(join(sandbox.userData, 'recentFiles.json')))
      : { files: [] };

const metadataSchema = v.looseObject({ metadata: v.optional(v.unknown()) });
interface IStoredWork {
    readonly annotationMutationGeneration: number;
}

/** What the released app shows after it replays the drafts over its read of the document, and what it then stores itself. */
function replay(app: NonNullable<typeof legacy>, stored: unknown, revision: string): { work: TObservedWork; payload: IStoredWork } {
    const { annotationRecovery, annotationRecoveryInvalid } = app.decodeWorkspaceTabDrafts(stored, () => undefined);
    if (annotationRecoveryInvalid || !annotationRecovery) {
        throw new Error('The released app refused the drafts');
    }
    const annotations = new app.AnnotationStore();
    annotations.replaceFromDocument(SAVED, [], undefined, [], [], false, revision);
    const restored = app.restoreCanonicalAnnotationRecovery(annotations, annotationRecovery.payload);
    const drafts = mode === 'cancel' ? [] : restored.drafts;
    // The released app marks every part it finds as changed, so a part that only repeats the file is a fault.
    const { bookmarks, pageLabels, openingPage } = app.readWorkspaceRecoveryMetadata(annotationRecovery.payload) ?? {};
    const payload = {
        ...app.captureCanonicalAnnotationRecovery(
            annotations,
            drafts.map(({ annotationId, kind, text, geometry, generation }) => ({
                annotationId,
                kind,
                text,
                generation,
                canonicalRevision: annotations.get(annotationId)!.revision,
                ...(geometry ? { geometry } : {}),
            })),
        ),
        metadata: v.parse(metadataSchema, annotationRecovery.payload).metadata ?? {},
    };
    const work = {
        annotations: annotations.list().map((annotation) => {
            const draft = drafts.find(({ annotationId }) => annotationId === annotation.identity.id);
            if (!draft) {
                return annotation;
            }
            return annotation.kind === 'text-box'
                ? { ...annotation, text: draft.text, rect: draft.geometry ?? annotation.rect }
                : { ...annotation, contents: draft.text };
        }),
        editors: drafts.map(({ annotationId }) => ({ annotationId, accepted: annotations.get(annotationId) })),
        metadata: {
            ...(bookmarks ? { bookmarks: bookmarks.items } : {}),
            ...(pageLabels ? { pageLabels: pageLabels.ranges } : {}),
            ...(openingPage ? { openingPage: openingPage.page } : {}),
        },
        lostEditors:
            (restored.draftErrors?.length ?? 0) + restored.drafts.filter(({ annotationId }) => !annotations.get(annotationId)).length,
    };
    return { work, payload };
}

const removedDocuments = (await legacy?.store.collectStaleDocuments()) ?? 0;
const unreadable: IUnreadableEntry[] = [];
const checkpoints = await readWorkspaceCheckpoints(port, unreadable);
const ids = (await port.list('documents')).sort();
const named = [...checkpoints.values()].flatMap((item) => Object.values(item?.tabs ?? {}).map((tab) => tab.directory)).sort();
const referenced = named.filter((id) => ids.includes(id));
/** The documents whose tab says they have a password; the released app keeps that nowhere else. */
const passwords = new Set(
    [...checkpoints.values()].flatMap((item) => {
        if (!item) {
            return [];
        }
        const { layout, tabs } = v.parse(windowSchema, item);
        return (decodeStoredWorkspaceCheckpoint(layout?.checkpoint)?.tabs ?? []).flatMap(({ tabId, wasEncrypted }) =>
            wasEncrypted ? [tabs[tabId]?.directory] : [],
        );
    }),
);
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
    const entry = await legacy?.store.reopenStoredDocument(id, { ownerWebContentsId: owner });
    const manifest = entry?.doc.snapshot() ?? decodeManifest(await readFile(join(dir, MANIFEST_NAME)));
    const { destination, current, pendingPublish, unsettled } = manifest;
    if (!destination || entry?.doc.state().damaged) {
        throw new Error('Missing or damaged document');
    }
    const path = external(destination);
    for (const record of [...(unsettled ?? []), ...(pendingPublish ? [pendingPublish] : [])]) {
        external(record.destination);
        if (record.temp !== undefined) {
            external(record.temp);
        }
    }
    // Until a document has bytes of its own, its file is revision 1.
    const revision = current?.id ?? 1;
    const saved = await readFile(destination).catch((error: unknown) => {
        if (error instanceof Error && 'code' in error && error.code === 'ENOENT') {
            return null;
        }
        throw error;
    });
    const destinationDigest = saved && digestOf(saved);
    const digest = current ? await prefixDigest(current) : destinationDigest;
    if (digest && legacy && entry && digestOf(await legacy.store.readOpenDocument(entry, 0, legacy.store.statOpenDocument(entry).size)) !== digest) {
        throw new Error('Reopened bytes differ from the committed prefix');
    }
    let drafts = null;
    let work = null;
    if (manifest.drafts) {
        const data = entry ? entry.doc.state().drafts : await json(join(dir, manifest.drafts));
        const { annotationRecovery: draft } = v.parse(draftSchema, data);
        if (
            draft.workingByteRevision !== String(revision) ||
            // The native app names the document by its directory alone.
            (draft.workingCopyRef === null
                ? draft.documentInstanceId !== id
                : !isInside(dir, draft.workingCopyRef) || (entry && draft.workingCopyRef !== entry.ref)) ||
            !draft.payload
        ) {
            throw new Error('Draft is not bound to this working revision');
        }
        drafts = jsonDigest(draft.payload);
        if (legacy && entry && draft.artifactId === 'document-drafts') {
            const token = legacy.store.documentRevisionToken(entry);
            const replayed = replay(legacy, draft, token);
            work = replayed.work;
            if (stores) {
                const { payload } = replayed;
                const stored = await legacy.checkpoints.setWorkspaceDocumentDrafts(
                    {
                        artifactId: draft.artifactId,
                        documentInstanceId: 'instance-2',
                        workingCopyRef: requireDocumentRef(entry.ref),
                        workingByteRevision: token,
                        annotationMutationGeneration: payload.annotationMutationGeneration,
                        payload,
                    },
                    owner,
                );
                if (!stored) {
                    throw new Error('The released app did not store the drafts');
                }
            }
        }
    }
    documents.push({
        id,
        current: digest,
        revision,
        drafts,
        work,
        dirty: entry?.doc.state().dirty ?? isDirty(manifest),
        destination: path,
        destinationDigest,
        history: await Promise.all(manifest.history.filter(hasFile).map(async (rev) => ({ id: rev.id, digest: await prefixDigest(rev) }))),
        pendingPublish: !!pendingPublish,
        unsettled: unsettled?.length ?? 0,
        protected: passwords.has(id),
    });
}
await legacy?.store.settleOpenDocuments();
const result: TObservation = {
    version: 1,
    reader: 'legacy',
    mode,
    documents,
    checkpoints: referenced,
    strays: { unreadable: unreadable.length, dangling: named.length - referenced.length },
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
