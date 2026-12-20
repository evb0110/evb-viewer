import { mkdir, mkdtemp, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/manifest';
import { getAppTempNamespacePath, getAppTempUserId } from '@node-runtime/appTempNamespace';
import { readCheckpoint, waitForCheckpoint } from '@scripts/release/rehearsal/installedProfile';

describe('installed update proof', () => {
    it('follows the live manifest from open editor to committed text and refuses a duplicate', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'installed-proof-'));
        onTestFinished(async () => {
            vi.unstubAllEnvs();
            await rm(root, { recursive: true, force: true });
        });
        vi.stubEnv('EVB_APP_STATE_DIR', root);
        const profile = join(root, 'profile');
        const source = join(root, 'claim #1.pdf');
        const namespace = getAppTempNamespacePath(profile, root, getAppTempUserId(), process.platform === 'win32');
        const directory = join(namespace, 'document-store', DOCUMENTS_DIR, 'document');
        await mkdir(directory, { recursive: true });
        const note = { annotation: 'a1', text: 'same note' };
        const entity = { identity: { id: note.annotation }, text: note.text };
        const draft = { annotationId: note.annotation, text: note.text };
        const write = async (name: string, drafts: (typeof draft)[], entities = [entity]) => {
            const annotationRecovery = {
                artifactId: 'document-drafts',
                workingByteRevision: '1',
                payload: { version: 3, entities, drafts },
            };
            await writeFile(join(directory, name), JSON.stringify({ annotationRecovery }));
        };
        const pointTo = (drafts: string) =>
            writeFile(
                join(directory, MANIFEST_NAME),
                JSON.stringify({
                    version: 1,
                    ext: 'pdf',
                    next: 2,
                    history: [],
                    destination: source,
                    drafts,
                }),
            );
        await write('drafts-open.json', [draft]);
        await write('drafts-committed.json', []);
        await pointTo('drafts-open.json');
        expect(await readCheckpoint(profile, source, { draft: note.text })).toMatchObject({ annotation: note.annotation });
        expect(await readCheckpoint(profile, source, note)).toBeUndefined();
        await pointTo('drafts-committed.json');
        expect(await readCheckpoint(profile, source, { draft: note.text })).toBeUndefined();
        expect(await readCheckpoint(profile, source, { ...note, annotation: 'other' })).toBeUndefined();
        expect(await waitForCheckpoint(profile, source, note)).toMatchObject({ annotation: note.annotation });
        await write('drafts-duplicate.json', [], [entity, entity]);
        await pointTo('drafts-duplicate.json');
        await expect(readCheckpoint(profile, source, note)).rejects.toThrow();
    });
});
