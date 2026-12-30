import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { readFile, readdir } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import * as v from 'valibot';
import { isErrnoException } from '@contracts/runtimeGuards';
import { decodeManifest, DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/manifest';

// Only inspect the durable records. Reading the editor DOM or finding a
// superseded drafts file cannot prove the next process will recover the note.
const editorKind = v.picklist(['text-box', 'note']);
const identity = v.object({ id: v.string() });
export interface IInstalledNote {
    readonly annotation: string;
    readonly kind: v.InferOutput<typeof editorKind>;
    readonly text: string;
}
const recoverySchema = v.object({
    annotationRecovery: v.object({
        artifactId: v.literal('document-drafts'),
        workingByteRevision: v.string(),
        payload: v.object({
            version: v.literal(3),
            drafts: v.array(v.object({ annotationId: v.string(), kind: editorKind, text: v.string() })),
            entities: v.array(
                v.variant('kind', [
                    v.object({ identity, kind: v.literal('text-box'), text: v.string() }),
                    v.object({ identity, kind: v.literal('note'), contents: v.string() }),
                ]),
            ),
        }),
    }),
});

export async function fingerprint(path: string) {
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(path)) {
        hash.update(chunk);
    }
    return hash.digest('hex');
}

type TCheckpoint = { readonly draft: string } | IInstalledNote;

export async function readCheckpoint(profile: string, source: string, expected: TCheckpoint) {
    const matches = [];
    const documents = join(profile, 'document-store', DOCUMENTS_DIR);
    for (const entry of await readdir(documents, { withFileTypes: true })) {
        if (!entry.isDirectory()) {
            continue;
        }
        const directory = join(documents, entry.name);
        const manifest = decodeManifest(await readFile(join(directory, MANIFEST_NAME)));
        if (manifest.destination !== source || !manifest.drafts) {
            continue;
        }
        const bytes = await readFile(join(directory, manifest.drafts));
        const { annotationRecovery: recovery } = v.parse(recoverySchema, JSON.parse(bytes.toString('utf8')));
        const { drafts, entities } = recovery.payload;
        for (const entity of entities) {
            const { id: annotation } = entity.identity;
            const editors = drafts.filter((draft) => draft.annotationId === annotation);
            assert.ok(editors.length <= 1, 'Duplicate open editor');
            const [editor] = editors;
            if (editor) {
                assert.equal(editor.kind, entity.kind, 'Draft and entity disagree about the annotation type');
            }
            const text = entity.kind === 'text-box' ? entity.text : entity.contents;
            const match =
                'draft' in expected
                    ? editor?.text === expected.draft
                    : !editor && entity.kind === expected.kind && annotation === expected.annotation && text === expected.text;
            if (!match) {
                continue;
            }
            assert.equal(entities.filter((item) => item.identity.id === annotation).length, 1);
            matches.push({
                directory,
                annotation,
                kind: entity.kind,
                revision: recovery.workingByteRevision,
                sha256: createHash('sha256').update(bytes).digest('hex'),
            });
        }
    }
    assert.ok(matches.length <= 1, 'The note was recovered more than once');
    return matches[0];
}

export async function waitForCheckpoint(profile: string, source: string, expected: TCheckpoint) {
    const deadline = Date.now() + 20_000;
    do {
        try {
            const found = await readCheckpoint(profile, source, expected);
            if (found) {
                return found;
            }
        } catch (error) {
            // The manifest and the previous immutable drafts file can be
            // replaced between reads while the user is still typing.
            if (!(isErrnoException(error) && error.code === 'ENOENT')) {
                throw error;
            }
        }
        await delay(100);
    } while (Date.now() < deadline);
    throw new Error('The installed client did not checkpoint the ' + ('draft' in expected ? 'open editor' : 'committed note'));
}

export function waitForComposition(profile: string, source: string, text: string) {
    return waitForCheckpoint(profile, source, { draft: text });
}
