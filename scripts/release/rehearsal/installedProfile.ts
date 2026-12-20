import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { readFile, readdir } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import * as v from 'valibot';
import { isErrnoException } from '@contracts/runtimeGuards';
import { decodeManifest, DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/manifest';
import { getAppStateDir, getAppTempNamespacePath, getAppTempUserId } from '@node-runtime/appTempNamespace';

// Only inspect the durable records. Reading the editor DOM or finding a
// superseded drafts file cannot prove the next process will recover the note.
const recoverySchema = v.object({
    annotationRecovery: v.object({
        artifactId: v.literal('document-drafts'),
        workingByteRevision: v.string(),
        payload: v.object({
            version: v.literal(3),
            drafts: v.array(v.object({ annotationId: v.string(), text: v.string() })),
            entities: v.array(v.object({ identity: v.object({ id: v.string() }), text: v.optional(v.string()) })),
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

type TCheckpoint = { readonly draft: string } | { readonly annotation: string; readonly text: string };

export async function readCheckpoint(profile: string, source: string, expected: TCheckpoint) {
    const matches = [];
    const namespace = getAppTempNamespacePath(profile, getAppStateDir(), getAppTempUserId(), process.platform === 'win32');
    const documents = join(namespace, 'document-store', DOCUMENTS_DIR);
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
        const ids =
            'draft' in expected
                ? drafts.filter((draft) => draft.text === expected.draft).map((draft) => draft.annotationId)
                : entities
                      .filter(
                          (entity) =>
                              entity.identity.id === expected.annotation &&
                              entity.text === expected.text &&
                              !drafts.some((draft) => draft.annotationId === expected.annotation),
                      )
                      .map((entity) => entity.identity.id);
        for (const annotation of ids) {
            assert.equal(entities.filter((item) => item.identity.id === annotation).length, 1);
            matches.push({
                directory,
                annotation,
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
