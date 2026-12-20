import { copyFile, mkdir, mkdtemp, readdir, readFile, writeFile, rm, symlink } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { PDFDocument, PDFHexString } from 'pdf-lib';
import { describe, expect, it, vi } from 'vitest';
import { DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/manifest';
import { getAppTempNamespacePath, getAppTempUserId } from '@node-runtime/appTempNamespace';
import { savedNotes } from '@scripts/release/rehearsal/installedProof';
import { checkLegacyProxy } from '@scripts/release/rehearsal/installedMcp';
import { displaceExecutable } from '@scripts/release/rehearsal/installedReader';
import {
    readCheckpoint,
    rendererFiles,
    seedNextProfile,
    waitForCheckpoint,
    withBlockedDraftWrites,
} from '@scripts/release/rehearsal/installedProfile';

describe('installed update proof', () => {
    it('keeps the disabled executable on the installation drive and outside the repair destination', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'Custom Location '));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const install = join(root, 'EVB Viewer');
        await mkdir(install);
        const executable = join(install, 'EVB Viewer.exe');
        await writeFile(executable, 'withdrawn');
        const displaced = await displaceExecutable(executable);
        expect(dirname(dirname(displaced))).toBe(root);
        expect(await readdir(install)).toEqual([]);
        await writeFile(executable, 'repair', { flag: 'wx' });
        expect(await readFile(displaced, 'utf8')).toBe('withdrawn');
        expect(await readFile(executable, 'utf8')).toBe('repair');
    });

    it('requires a live legacy proxy before and after the installer attempt', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'EVB Viewer '));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const executable = join(root, process.platform === 'win32' ? 'EVB Viewer.exe' : 'EVB Viewer');
        if (process.platform === 'win32') {
            await copyFile(process.execPath, executable);
        } else {
            await symlink(process.execPath, executable);
        }
        const asar = join(root, 'resources', 'app.asar');
        const script = join(asar, 'scripts', 'evb-mcp-proxy.mjs');
        await mkdir(join(asar, 'scripts'), { recursive: true });
        await copyFile(join(process.cwd(), 'scripts', 'evb-mcp-proxy.mjs'), script);
        let attempted = false;
        await checkLegacyProxy(executable, asar, async () => {
            attempted = true;
            await rm(script);
        });
        expect(attempted).toBe(true);

        // A client returning the expected JSON itself never reached the authenticated listener.
        await writeFile(script, `process.stdin.once('data', () => console.log('{"jsonrpc":"2.0","id":1,"result":{}}'));`);
        await expect(checkLegacyProxy(executable, asar)).rejects.toThrow('Proxy did not reach the authenticated listener');
    });

    it('blocks a new snapshot and restores every file even when the input driver fails', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'installed-checkpoint-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const directory = join(root, 'document');
        await mkdir(directory);
        const path = join(directory, MANIFEST_NAME);
        await writeFile(path, 'original checkpoint');
        await expect(
            withBlockedDraftWrites(directory, async () => {
                await expect(writeFile(join(directory, 'new-draft.json'), 'new text')).rejects.toThrow();
                throw new Error('input refused');
            }),
        ).rejects.toThrow('input refused');
        expect(await readdir(root)).toEqual(['document']);
        expect(await readdir(directory)).toEqual([MANIFEST_NAME]);
        expect(await readFile(path, 'utf8')).toBe('original checkpoint');
        await writeFile(join(directory, 'new-draft.json'), 'continued editing');
    });

    it('reserves a separate Next profile and detects installation damage or new files', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'installed-next-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const profile = join(root, 'EVB Viewer');
        const next = join(root, 'EVB Viewer Next');
        const verify = await seedNextProfile(profile);
        await expect(seedNextProfile(profile)).rejects.toMatchObject({ code: 'EEXIST' });
        await mkdir(profile);
        await writeFile(join(profile, 'settings.json'), '{"version":2}');
        await verify();
        const unexpected = join(next, 'native-migration');
        await mkdir(unexpected);
        await expect(verify()).rejects.toThrow();
        await rm(unexpected, { recursive: true });
        await writeFile(join(next, 'settings.json'), '{"version":2}');
        await expect(verify()).rejects.toThrow();
    });

    it('detects changed or missing renderer data without decoding Chromium files', async ({ onTestFinished }) => {
        const root = await mkdtemp(join(tmpdir(), 'installed-renderer-'));
        onTestFinished(() => rm(root, { recursive: true, force: true }));
        const directory = join(root, 'Local Storage', 'leveldb');
        await mkdir(directory, { recursive: true });
        const path = join(directory, '000001.log');
        await writeFile(path, Buffer.from([0, 255, 123]));
        const before = await rendererFiles(root);
        await writeFile(path, Buffer.from([0, 255, 124]));
        expect(await rendererFiles(root)).not.toEqual(before);
        await rm(path);
        await expect(rendererFiles(root)).rejects.toThrow('Missing renderer storage');
    });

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
            const namespace = getAppTempNamespacePath(profile, root, getAppTempUserId(), process.platform === 'win32');
            const directory = join(namespace, 'document-store', DOCUMENTS_DIR, 'document');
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
