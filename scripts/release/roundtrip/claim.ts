import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import * as v from 'valibot';
import { STORE, type TSandbox } from './sandbox';
import { diffSnapshots, snapshot, type TSnapshot } from './treeSnapshot';

/** The files of a profile, and what the store's records say. */
interface IProfile {
    readonly files: TSnapshot;
    readonly records: ReadonlyMap<string, unknown>;
}

export async function readProfile(sandbox: TSandbox): Promise<IProfile> {
    const files = await snapshot(sandbox);
    const records = new Map<string, unknown>();
    for (const path of files.keys()) {
        if (path.startsWith(`${STORE}/`) && path.endsWith('.json')) {
            records.set(path, JSON.parse(await readFile(join(sandbox.root, path), 'utf8')));
        }
    }
    return { files, records };
}

const fields = v.record(v.string(), v.unknown());
const manifestSchema = v.looseObject({ drafts: v.string() });
const entitySchema = v.looseObject({ kind: v.string(), identity: v.looseObject({ id: v.string() }), revision: v.number() });
const editorSchema = v.looseObject({ annotationId: v.string(), canonicalRevision: v.number(), text: v.string() });
const draftSchema = v.strictObject({
    annotationRecovery: v.looseObject({
        payload: v.looseObject({
            changedFields: v.record(v.string(), v.array(v.string())),
            entities: v.array(entitySchema),
            drafts: v.array(editorSchema),
        }),
    }),
});

/**
 * What an app may write differently when it stores work it took over; `*` is any key. Everything else in the draft must
 * stay equal, by content: `null` is an absent key, and lists that name their entries have no order.
 */
const MAY_CHANGE = [
    // Who holds the document, and how often its annotations changed.
    'documentInstanceId',
    'workingCopyRef',
    'annotationMutationGeneration',
    'payload/annotationMutationGeneration',
    'payload/metadata/*/revision',
    // Digests of what the file holds of the changed fields. The native app writes none.
    'payload/heldFields',
    // The counters and the clock of one annotation.
    'payload/entities/*/revision',
    'payload/entities/*/persistedRevision',
    'payload/entities/*/modifiedAt',
    // What the native app notes beside an open editor; the released app reads none of it.
    'payload/entities/*/identity/draftStyle',
    'payload/entities/*/identity/draftCommitted',
    'payload/entities/*/identity/draftRevision',
    'payload/entities/*/identity/draftDetached',
    'payload/entities/*/identity/draftGrows',
    'payload/entities/*/identity/draftEditor',
    'payload/drafts/*/style',
    'payload/drafts/*/ownerTabId',
    // An editor counts its own changes and names the revision of its annotation, which is checked.
    'payload/drafts/*/generation',
    'payload/drafts/*/canonicalRevision',
].map((path) => path.split('/'));

const mayChange = (path: readonly string[]) =>
    MAY_CHANGE.some((allowed) => allowed.length <= path.length && allowed.every((part, index) => part === '*' || part === path[index]));

/** The paths of the values that differ. A number may lose its last binary digit on the way through JSON. */
function differences(before: unknown, after: unknown, path: readonly string[] = []): string[][] {
    if ((before ?? null) === (after ?? null)) {
        return [];
    }
    if (typeof before === 'number' && typeof after === 'number' && Math.abs(before - after) < 1e-12) {
        return [];
    }
    const lists = [before, after].filter((value) => Array.isArray(value));
    const comparable = typeof before === 'object' && typeof after === 'object' && before && after && lists.length !== 1;
    if (!comparable || (lists[0] && lists[0].length !== lists[1]?.length)) {
        return [[...path]];
    }
    const old = new Map<string, unknown>(Object.entries(before));
    const next = new Map<string, unknown>(Object.entries(after));
    return [...new Set([...old.keys(), ...next.keys()])].flatMap((key) => differences(old.get(key), next.get(key), [...path, key]));
}

const textField = (entity: { readonly kind: string }) => (entity.kind === 'text-box' ? 'text' : 'contents');

/** The draft with every list that names its entries keyed by those names. */
function decode(record: unknown) {
    const { annotationRecovery } = v.parse(draftSchema, record);
    const { payload, ...envelope } = annotationRecovery;
    const entities = new Map(payload.entities.map((entity) => [entity.identity.id, entity]));
    const editors = new Map(
        payload.drafts.map((editor) => {
            const entity = entities.get(editor.annotationId);
            // The native app always writes the box of a label's editor, the released app only a moved one.
            return [editor.annotationId, entity?.kind === 'text-box' ? { ...editor, geometry: editor.geometry ?? entity.rect } : editor];
        }),
    );
    assert.equal(entities.size, payload.entities.length, 'An annotation twice in the draft');
    assert.equal(editors.size, payload.drafts.length, 'An editor twice in the draft');
    const changedFields = new Map(Object.entries(payload.changedFields).map(([id, names]) => [id, [...names].sort()]));
    return { envelope, payload, entities, editors, changedFields };
}

function comparable({ envelope, payload, entities, editors, changedFields }: ReturnType<typeof decode>) {
    return {
        ...envelope,
        payload: {
            ...payload,
            entities: Object.fromEntries(entities),
            drafts: Object.fromEntries(editors),
            changedFields: Object.fromEntries(changedFields),
        },
    };
}

function checkDraft(before: unknown, after: unknown, cancelled: boolean) {
    const [old, next] = [decode(before), decode(after)];
    for (const { annotationId, canonicalRevision } of next.editors.values()) {
        assert.equal(canonicalRevision, next.entities.get(annotationId)?.revision, 'An editor names another state of its annotation');
    }
    for (const [id, editor] of old.editors) {
        const entity = old.entities.get(id);
        assert.ok(entity, 'An editor without its annotation');
        const field = textField(entity);
        const accepted = v.parse(fields, entity)[field] !== '';
        if (cancelled) {
            old.editors.delete(id);
            // Without an accepted text there may be nothing to go back to.
            if (!accepted && !next.entities.has(id)) {
                old.entities.delete(id);
                old.changedFields.delete(id);
            }
        } else if (!next.editors.has(id)) {
            assert.ok(!accepted, 'Text that is only typed replaced an accepted one in the draft');
            old.editors.delete(id);
            old.entities.set(id, { ...entity, [field]: editor.text });
        }
    }
    const changed = differences(comparable(old), comparable(next)).filter((path) => !mayChange(path));
    assert.deepEqual(
        changed.map((path) => path.join('/')),
        [],
        'The draft changed more than an app may write differently',
    );
}

/**
 * An app that took the work over stored it again: a new draft in place of the old one, the name of its file in the
 * manifest, and nothing else. The released app also writes its window record again, with the same content.
 */
export function checkStored(before: IProfile, after: IProfile, cancelled = false) {
    const changes = diffSnapshots(before.files, after.files);
    const manifests = changes.filter(({ path }) => path.startsWith(`${STORE}/documents/`) && path.endsWith('/manifest.json'));
    const [manifest] = manifests;
    assert.ok(manifest && manifests.length === 1, 'The app did not store the work');
    const { path } = manifest;
    const [old, next] = [before, after].map(({ records }) => v.parse(manifestSchema, records.get(path)));
    assert.ok(old && next);
    const drafts = [old, next].map((record) => path.replace(/manifest\.json$/u, record.drafts));
    const [oldDraft, newDraft] = drafts;
    assert.ok(oldDraft && newDraft && oldDraft !== newDraft, 'The app did not store the work');
    const unexpected = changes.filter((change) => {
        const { path: file, before: was, after: is } = change;
        const kept = was && is && was.mode === is.mode;
        if (file === path) {
            return !kept;
        }
        if (file === oldDraft) {
            return !was || is;
        }
        if (file === newDraft) {
            return was || !is;
        }
        const window = file === `${STORE}/workspaces/webcontents-7.json`;
        return !(window && kept && isDeepStrictEqual(before.records.get(file), after.records.get(file)));
    });
    assert.deepEqual(
        unexpected.map((change) => change.path),
        [],
        'Storing the work changed another file',
    );
    assert.equal(before.files.get(oldDraft)?.mode, after.files.get(newDraft)?.mode, 'The new draft has other permissions');
    assert.deepEqual(
        differences({ ...old, drafts: null }, { ...next, drafts: null }).map((changed) => changed.join('/')),
        [],
        'The manifest changed more than the name of the draft',
    );
    checkDraft(before.records.get(oldDraft), after.records.get(newDraft), cancelled);
}
