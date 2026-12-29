import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { mkdir, readFile, readdir, rm, stat, symlink, writeFile } from 'node:fs/promises';
import { cloneProfile } from '@scripts/release/roundtrip/cloneProfile';
import { bytesOf, DRAFT, jsonDigest, payloadDigest } from '@scripts/release/roundtrip/payloads';
import { prepareLegacy, writeFixture } from '@scripts/release/roundtrip/runChild';
import { checkTakenBack, dropCopiedNotes, readStored, runRoundtrip, runScenario } from '@scripts/release/roundtrip/roundtrip';
import { createSandbox, createWorkDir, REPO_ROOT, STORE } from '@scripts/release/roundtrip/sandbox';
import type { TFault } from '../../fixtures/release/roundtrip/faultyApp';

describe('private legacy recovery', () => {
    let root: string;
    beforeEach(async () => {
        root = await createWorkDir(join(REPO_ROOT, '.devkit', `round trip ${randomUUID()}`));
    });
    afterEach(async () => {
        await rm(root, { recursive: true, force: true });
    });

    it('rejects ambiguous native adapters before creating a profile', async () => {
        await expect(
            runRoundtrip({ workDir: join(root, 'unused'), nativeStoreTests: 'viewer-tests', nativeReader: 'other' }),
        ).rejects.toThrow('Choose the native store test binary or external adapters');
        expect(await readdir(root)).toEqual([]);
    });

    it('refuses an existing directory, non-scratch target and symlinked ancestors', async () => {
        await expect(createWorkDir(root)).rejects.toMatchObject({ code: 'EEXIST' });
        await expect(createWorkDir(join(REPO_ROOT, 'unsafe'))).rejects.toThrow('fresh directory');
        const other = join(root, 'other');
        await mkdir(other);
        await symlink(other, join(root, 'alias'), 'junction');
        await expect(createWorkDir(join(root, 'alias', 'nested', 'new'))).rejects.toThrow();
        expect(await readdir(other)).toEqual([]);
    });

    it('never follows a link inside the fixture or a relative pending destination', async () => {
        const source = await createSandbox(join(root, 'source'));
        const target = await createSandbox(join(root, 'target'));
        const doc = join(source.storeRoot, 'documents', 'one');
        await mkdir(doc, { recursive: true });
        await writeFile(join(doc, 'manifest.json'), JSON.stringify({ pendingPublish: { destination: '../../outside.pdf' } }));
        expect((await cloneProfile(source, target)).unresolved).toEqual([`${STORE}/documents/one/manifest.json`]);
        const redirected = await createSandbox(join(root, 'redirected'));
        await symlink(target.external, join(redirected.appState, 'link'), 'junction');
        await expect(cloneProfile(source, redirected)).rejects.toThrow('Unsafe link');
        await symlink(target.external, join(source.external, 'alias'), 'junction');
        await expect(cloneProfile(source, await createSandbox(join(root, 'other')))).rejects.toThrow('Unsafe link');
    });

    it.skipIf(process.platform === 'win32')('executes a single path with spaces and fails on adapter errors', async () => {
        const sandbox = await createSandbox(join(root, 'sandbox'));
        const command = join(root, 'failed adapter');
        await writeFile(command, '#!/bin/sh\nexit 23\n', { mode: 0o700 });
        const adapter = { command: '/bin/sh', args: [command] };
        await expect(writeFixture(sandbox, 'graceful-quit', adapter)).rejects.toThrow('write failed (23)');
        await expect(writeFixture(sandbox, 'saved-then-crash', adapter)).rejects.toThrow('write failed (23)');
    });

    it.skipIf(process.platform === 'win32')('rejects premature exit, a self-kill and mismatched crash markers', async () => {
        const sandbox = await createSandbox(join(root, 'sandbox'));
        const command = join(root, 'misbehaving adapter');
        const run = async (body: string) => {
            await writeFile(command, `#!/bin/sh\n${body}\n`, { mode: 0o700 });
            return writeFixture(sandbox, 'saved-then-crash', { command: '/bin/sh', args: [command] });
        };
        await expect(run('exit 0')).rejects.toThrow('exited before the parent');
        await expect(run('kill -KILL "$$"')).rejects.toThrow('write failed (SIGKILL)');
        for (const marker of [
            { writer: 'legacy', scenario: 'saved-then-crash', end: 'crash' },
            { writer: 'native', scenario: 'redo-prefix-crash', end: 'crash' },
            { writer: 'native', scenario: 'saved-then-crash', end: 'exit' },
            { writer: 'native', scenario: 'saved-then-crash', end: 'crash', extra: true },
        ]) {
            await expect(run(`echo 'ROUNDTRIP-RESULT ${JSON.stringify(marker)}'`)).rejects.toThrow('Invalid crash marker');
        }
    });

    it.skipIf(process.platform === 'win32')('does not count a timeout or incomplete marker as an injected interruption', async () => {
        const sandbox = await createSandbox(join(root, 'sandbox'));
        const command = join(root, 'stalled adapter');
        const incomplete = 'ROUNDTRIP-RESULT {"writer":"native","scenario":"saved-then-crash","end":"crash"}';
        await writeFile(command, `#!/bin/sh\nprintf '%s' '${incomplete}'\nexec sleep 10\n`, { mode: 0o700 });
        await expect(writeFixture(sandbox, 'saved-then-crash', { command: '/bin/sh', args: [command] }, 500)).rejects.toThrow(
            'write timed out',
        );
    });

    it('recovers edits after Save As, draft binding, both recent paths and the longer redo prefix', async () => {
        const report = await runRoundtrip({ workDir: join(root, 'run'), scenarios: ['forward-edits-crash', 'redo-prefix-crash'] });
        expect(report.u2).toBe('not-evaluated');
        expect(report.runs).toMatchObject([
            {
                status: 'pass',
                writer: { signal: 'SIGKILL', interruptedByParent: true },
                recovery: {
                    recentFiles: ['external/later/report.pdf', 'external/report.pdf'],
                    documents: [{ current: payloadDigest('editedAgain'), drafts: jsonDigest(DRAFT), dirty: true }],
                },
            },
            {
                status: 'pass',
                reread: {
                    documents: [
                        {
                            current: payloadDigest('original', 'appendA'),
                            history: expect.arrayContaining([
                                expect.objectContaining({ digest: payloadDigest('original', 'appendA', 'appendB') }),
                            ]),
                        },
                    ],
                },
            },
        ]);
        for (const side of ['fixture', 'clone']) {
            const directory = join(report.runs[0]!.root, side, 'external');
            expect(await readFile(join(directory, 'report.pdf'))).toEqual(Buffer.from(bytesOf('original')));
            expect(await readFile(join(directory, 'later', 'report.pdf'))).toEqual(Buffer.from(bytesOf('edited')));
        }
    }, 60_000);

    it('keeps the unsaved work of the released app through a crash and a second start', async () => {
        const { runs } = await runRoundtrip({
            workDir: join(root, 'work'),
            scenarios: [
                'draft-comment-crash',
                'draft-comments-crash',
                'draft-text-box-reopened-crash',
                'draft-raced-save-crash',
                'draft-saved-crash',
                'draft-saved-label-crash',
                'draft-saved-label-style-crash',
                'draft-metadata-crash',
                'draft-metadata-removed-crash',
                'draft-bookmarks-removed-crash',
                'draft-page-change-crash',
                'draft-decrypted-crash',
            ],
        });
        expect(runs).toHaveLength(12);
        for (const run of runs) {
            expect(run).toMatchObject({ status: 'pass', reread: { documents: [{ dirty: true, work: { lostEditors: 0 } }] } });
        }
        const cancelled = runs.filter((run) => 'cancelled' in run).map((run) => run.scenario);
        expect(cancelled).toEqual(['draft-text-box-reopened-crash', 'draft-saved-label-crash', 'draft-saved-label-style-crash']);
    }, 240_000);

    describe.skipIf(process.platform === 'win32')('with an app that has one deliberate fault', () => {
        async function exchange(fault: TFault, side: 'reader' | 'writer') {
            const child = join(REPO_ROOT, 'tests', 'fixtures', 'release', 'roundtrip');
            const command = join(root, 'faulty app');
            const quoted = [process.execPath, '--import', pathToFileURL(join(child, 'hooks.mjs')).href, '--import', 'tsx']
                .concat(join(child, 'faultyApp.ts'))
                .map((part) => `'${part}'`)
                .join(' ');
            const env = `RT_FAULT=${fault} TSX_TSCONFIG_PATH='${join(REPO_ROOT, 'tsconfig.base.json')}'`;
            await writeFile(command, `#!/bin/sh\nexec env ${env} ${quoted} "$@"\n`, { mode: 0o700 });
            // One label that was accepted, then opened again and typed into.
            const legacy = await prepareLegacy(root);
            return runScenario(join(root, 'exchange'), 'draft-text-box-reopened-crash', {
                label: fault,
                writer: legacy,
                reader: legacy,
                [side]: { command: '/bin/sh', args: [command] },
            });
        }

        it.each(['reader', 'writer'] as const)(
            'passes the honest app as the %s',
            async (side) => {
                await expect(exchange('none', side)).resolves.toMatchObject({ status: 'pass' });
            },
            120_000,
        );

        it.each([
            ['stores-nothing', 'reader', 'The app did not store the work'],
            ['changes-manifest', 'reader', 'The manifest changed more than the name of the draft'],
            ['changes-another-file', 'reader', 'Storing the work changed another file'],
            ['moves-annotation', 'reader', 'The draft changed more than an app may write differently'],
            ['stores-typed-as-accepted', 'reader', 'Text that is only typed replaced an accepted one in the draft'],
            ['reports-typed-as-accepted', 'reader', 'Text that is only typed counts as accepted'],
            ['forgets-accepted', 'reader', 'Lost the accepted state behind an open editor'],
            ['cancel-keeps-editor', 'reader', 'The draft changed more than an app may write differently'],
            ['cancel-accepts-typed', 'reader', 'The draft changed more than an app may write differently'],
            ['writes-when-taking-back', 'writer', 'Taking the work back changed persisted bytes'],
        ] as const)(
            'fails on %s',
            async (fault, side, message) => {
                await expect(exchange(fault, side)).rejects.toThrow(message);
            },
            120_000,
        );
    });

    describe('when the work comes back', () => {
        const FILE = 'file-v2:37:1766704000000000000:16777234:12345';
        const NOTE = `${FILE} changed-v1:1766704000000000001`;
        const OLD = { version: 1, ext: 'pdf', next: 2, history: [], baseline: `${FILE} content-v2:37:ab`, drafts: 'drafts.1.json' };
        const NOTED = { ...OLD, evbBaselineApproval: NOTE };

        /** Checks what became of `before` once `change` had run. */
        async function takeBack(before: object, after: object, writer: 'legacy' | 'native', change?: (documents: string) => Promise<void>) {
            const clone = await createSandbox(join(root, 'clone'));
            const documents = join(clone.storeRoot, 'documents');
            await mkdir(join(documents, 'one'), { recursive: true });
            await writeFile(join(documents, 'one', 'manifest.json'), JSON.stringify(before));
            await writeFile(join(documents, 'one', 'drafts.1.json'), '{"text":"typed"}');
            const stored = await readStored(clone);
            await writeFile(join(documents, 'one', 'manifest.json'), JSON.stringify(after));
            await change?.(documents);
            return checkTakenBack(stored, await readStored(clone), writer);
        }

        it('allows no change, or one new note of the native app', async () => {
            await expect(takeBack(OLD, OLD, 'legacy')).resolves.toBeNull();
            await rm(join(root, 'clone'), { recursive: true });
            await expect(takeBack(OLD, NOTED, 'native')).resolves.toBe(`${STORE}/documents/one/manifest.json`);
        });

        it.each([
            ['a note of the released app', OLD, NOTED, 'legacy'],
            ['a changed note', NOTED, { ...OLD, evbBaselineApproval: `${NOTE}2` }, 'native'],
            ['a removed note', NOTED, OLD, 'native'],
            ['a note about another file', OLD, { ...OLD, evbBaselineApproval: 'file-v2:37:1:2:3 changed-v1:4' }, 'native'],
            ['a note in another form', OLD, { ...OLD, evbBaselineApproval: FILE }, 'native'],
            ['a new baseline beside the note', OLD, { ...NOTED, baseline: `${FILE} content-v2:37:cd` }, 'native'],
            ['a lost key beside the note', OLD, { ...NOTED, ext: undefined }, 'native'],
            ['another new key beside the note', OLD, { ...NOTED, evbTaking: true }, 'native'],
            ['another new key alone', OLD, { ...OLD, evbTaking: true }, 'native'],
        ] as const)('refuses %s', async (_, before, after, writer) => {
            await expect(takeBack(before, after, writer)).rejects.toThrow('Taking the work back changed persisted bytes');
        });

        it.each([
            ['another draft', (documents: string) => writeFile(join(documents, 'one', 'drafts.1.json'), '{"text":"other"}')],
            ['a lost draft', (documents: string) => rm(join(documents, 'one', 'drafts.1.json'))],
            ['one more file', (documents: string) => writeFile(join(documents, 'one', 'r1.pdf'), '')],
        ] as const)('refuses %s beside the note', async (_, change) => {
            await expect(takeBack(OLD, NOTED, 'native', change)).rejects.toThrow('Taking the work back changed persisted bytes');
        });
    });

    it('drops a copied note only if it names the file of the fixture', async () => {
        const fixture = await createSandbox(join(root, 'fixture'));
        const clone = await createSandbox(join(root, 'clone'));
        const file = join(fixture.external, 'report.pdf');
        await writeFile(file, 'pdf');
        const { size, mtimeNs, dev, ino } = await stat(file, { bigint: true });
        const copied = `file-v2:${size}:${mtimeNs}:${dev}:${ino} changed-v1:5`;
        const notes = { copied, first: copied, other: `file-v2:${size}:${mtimeNs}:${dev}:${ino + 1n} changed-v1:5`, none: undefined };
        const manifest = (id: string) => join(clone.storeRoot, 'documents', id, 'manifest.json');
        const text = (note?: string) => JSON.stringify({ version: 1, evbBaselineApproval: note, drafts: 'drafts.1.json' });
        const noteFirst = JSON.stringify({ evbBaselineApproval: copied, version: 1, drafts: 'drafts.1.json' });
        for (const [id, note] of Object.entries(notes)) {
            await mkdir(join(clone.storeRoot, 'documents', id), { recursive: true });
            await writeFile(manifest(id), id === 'first' ? noteFirst : text(note));
        }
        expect(await dropCopiedNotes(fixture, clone)).toEqual(['copied', 'first'].map((id) => `${STORE}/documents/${id}/manifest.json`));
        expect(await readFile(manifest('copied'), 'utf8')).toBe(text());
        expect(await readFile(manifest('first'), 'utf8')).toBe(text());
        expect(await readFile(manifest('other'), 'utf8')).toBe(text(notes.other));
        expect(await readFile(manifest('none'), 'utf8')).toBe(text());
    });

    it('keeps the last good state through a stale record, a full disk and a file that is away', async () => {
        const { runs } = await runRoundtrip({
            workDir: join(root, 'faults'),
            scenarios: ['stale-record-crash', 'full-disk-crash', 'unreachable-folder-crash', 'unreachable-file-crash'],
        });
        const kept = { dirty: true, drafts: jsonDigest(DRAFT) };
        expect(runs).toMatchObject([
            { status: 'pass', reread: { strays: { unreadable: 1, dangling: 1 }, documents: [kept] } },
            { status: 'pass', reread: { documents: [{ ...kept, current: payloadDigest('edited') }] } },
            {
                status: 'pass',
                reread: { documents: [{ ...kept, destinationDigest: null, current: payloadDigest('editedAgain') }] },
                returned: { documents: [{ ...kept, destinationDigest: payloadDigest('edited') }] },
            },
            {
                status: 'pass',
                reread: { documents: [{ ...kept, destinationDigest: null, current: null }] },
                returned: { documents: [{ ...kept, current: payloadDigest('original') }] },
            },
        ]);
    }, 60_000);

    it('settles interrupted publications privately before and after replacement', async () => {
        const { runs } = await runRoundtrip({
            workDir: join(root, 'transactions'),
            scenarios: ['publish-intent-crash', 'publish-ack-lost-crash', 'earlier-unsettled-crash'],
        });
        expect(runs).toMatchObject([
            {
                status: 'pass',
                inspection: { documents: [{ pendingPublish: true }] },
                reread: { documents: [{ dirty: true, pendingPublish: false, destinationDigest: payloadDigest('original') }] },
            },
            {
                status: 'pass',
                inspection: { documents: [{ pendingPublish: true }] },
                reread: { documents: [{ dirty: false, pendingPublish: false, destinationDigest: payloadDigest('edited') }] },
            },
            {
                status: 'pass',
                inspection: { documents: [{ unsettled: 1 }] },
                reread: { documents: [{ dirty: false, unsettled: 0, destinationDigest: payloadDigest('edited') }] },
            },
        ]);
        expect(await readFile(join(runs[2]!.root, 'fixture', 'external', '.report.pdf.evb-replaced'))).toEqual(
            Buffer.from(bytesOf('original')),
        );
        expect(await readFile(join(runs[2]!.root, 'clone', 'external', 'report.pdf'))).toEqual(Buffer.from(bytesOf('original')));
        expect(await readdir(join(runs[0]!.root, 'fixture', 'external'))).toHaveLength(2);
        expect(await readdir(join(runs[0]!.root, 'clone', 'external'))).toEqual(['report.pdf']);
    }, 60_000);

    it('reports destructive quarantine and escaped references as blocked while keeping the source intact', async () => {
        const { runs } = await runRoundtrip({
            workDir: join(root, 'blocked'),
            scenarios: ['newer-settings-schema', 'reference-outside-sandbox'],
        });
        expect(runs).toMatchObject([
            { status: 'blocked', reason: 'quarantine', recovery: { settings: { recovery: 'unsupported' } } },
            { status: 'blocked', reason: 'unresolved-reference' },
        ]);
        expect(runs[1]).not.toHaveProperty('recovery');
        const source = join(runs[0]!.root, 'fixture', 'profile', 'userData');
        expect(await readdir(source)).toEqual(['settings.json']);
        expect(await readFile(join(source, 'settings.json'), 'utf8')).toContain('"version":999');
    }, 60_000);
});
