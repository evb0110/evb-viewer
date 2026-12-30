import { mkdir, mkdtemp, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument, PDFHexString } from 'pdf-lib';
import { describe, expect, it, vi } from 'vitest';
import { DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/manifest';
import { savedNotes } from '@scripts/release/rehearsal/installedProof';
import { readCheckpoint, waitForCheckpoint } from '@scripts/release/rehearsal/installedProfile';

describe('installed update proof', () => {
    it('reads the original FreeText and the repaired sticky note independently from the PDF', async ({ onTestFinished }) => {
        const directory = await mkdtemp(join(tmpdir(), 'installed-pdf-'));
        onTestFinished(() => rm(directory, { recursive: true, force: true }));
        const file = join(directory, 'repaired.pdf');
        const pdf = await PDFDocument.create();
        const page = pdf.addPage();
        const label = PDFHexString.fromText('same text');
        for (const [id, subtype] of [
            ['1', 'FreeText'],
            ['2', 'Text'],
        ] as const) {
            const annotation = pdf.context.obj({
                Type: 'Annot',
                Subtype: subtype,
                NM: PDFHexString.fromText(id),
                Contents: label,
                Rect: [1, 2, 80, 90],
            });
            page.node.addAnnot(pdf.context.register(annotation));
        }
        await writeFile(file, await pdf.save());
        expect(await savedNotes(file)).toEqual([
            { annotation: '1', kind: 'text-box', text: 'same text' },
            { annotation: '2', kind: 'note', text: 'same text' },
        ]);
    });

    it.for(['text-box', 'note'] as const)(
        'follows the live %s manifest from editor to commit and refuses a duplicate',
        async (kind, { onTestFinished }) => {
            const root = await mkdtemp(join(tmpdir(), 'installed-proof-'));
            onTestFinished(async () => {
                vi.unstubAllEnvs();
                await rm(root, { recursive: true, force: true });
            });
            vi.stubEnv('EVB_APP_STATE_DIR', root);
            const profile = join(root, 'profile');
            const source = join(root, 'claim #1.pdf');
            const directory = join(profile, 'document-store', DOCUMENTS_DIR, 'document');
            await mkdir(directory, { recursive: true });
            const note = { kind, annotation: 'a1', text: 'same note' };
            const entity = {
                kind,
                identity: { id: note.annotation },
                ...(kind === 'text-box' ? { text: note.text } : { contents: note.text }),
            };
            const draft = { kind, annotationId: note.annotation, text: note.text };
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
            expect(await readCheckpoint(profile, source, { draft: note.text })).toMatchObject({ kind, annotation: note.annotation });
            expect(await readCheckpoint(profile, source, note)).toBeUndefined();
            await pointTo('drafts-committed.json');
            expect(await readCheckpoint(profile, source, { draft: note.text })).toBeUndefined();
            expect(await readCheckpoint(profile, source, { ...note, annotation: 'other' })).toBeUndefined();
            expect(await waitForCheckpoint(profile, source, note)).toMatchObject({ kind, annotation: note.annotation });
            expect(await readCheckpoint(profile, source, { ...note, kind: kind === 'note' ? 'text-box' : 'note' })).toBeUndefined();
            await write('drafts-duplicate.json', [], [entity, entity]);
            await pointTo('drafts-duplicate.json');
            await expect(readCheckpoint(profile, source, note)).rejects.toThrow();
        },
    );
});
