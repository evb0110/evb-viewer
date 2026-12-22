import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { PDFDocument, PDFName, PDFString } from 'pdf-lib';
import * as v from 'valibot';
import { describe, expect, it, vi } from 'vitest';
import { DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/manifest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import {
    a11ySnapshotSchema,
    cancelFailedRestart,
    installStagedUpdate,
    installStagedUpdateWithDirtySave,
    SETTINGS_UPDATES_ACTION,
    stageSuccessor,
    type TA11yProbe,
} from '@scripts/release/rehearsal/installedUpgrade';
import type { TInstalledReader } from '@scripts/release/rehearsal/installedReader';
import { PRIVATE_FEED_ROUTES } from '@scripts/release/rehearsal/privateFeedRoutes';
import type { IPrivateFeedHandle } from '@scripts/release/rehearsal/privateUpdateFeed';

type TUpdateState = 'Idle' | 'Checking' | 'Available' | 'Downloading' | 'Ready' | 'Held' | 'Exiting';

/**
 * Minimal model of Next's Settings page + Panel::Updates + tab/focus lifecycle
 * matching Track D's #2835 update flow:
 * - Settings opens as a tab page with focus in its search input (never the deleted modal).
 * - Filtering to "updates" leaves only the Updates section's primary action as the first Tab stop:
 *   Check (Idle), Download (Available), Install (Ready), Cancel (Held).
 * - Manual Check -> Available and Download -> Ready automatically open Panel::Updates (`selected = 0`).
 * - While State::Held (`accepting == false`), `close` is blocked by `may_close`, while `settings`
 *   remains allowed and refocuses the Settings search field.
 * - Closing the Settings tab restores focus to the PDF tab's active note editor.
 */
function createSettingsPageAppModel(options: {
    profileDir: string;
    stageDir: string;
    docDir: string;
    draftFile: string;
    noteAnnotation: string;
    nextTag: string;
    artifactName: string;
    artifactBytes: Buffer;
    initialState?: TUpdateState;
    openUpdatesModalOnAvailable?: boolean;
}) {
    const requests: Array<IPrivateFeedHandle['requests'][number]> = [];
    const artifactSha256 = createHash('sha256').update(options.artifactBytes).digest('hex');
    const artifactSha512 = createHash('sha512').update(options.artifactBytes).digest('base64');
    const feed: Pick<IPrivateFeedHandle, 'requests' | 'setPolicy' | 'asset'> = {
        requests,
        setPolicy: () => {},
        asset: (tag, name) =>
            tag === options.nextTag && name === options.artifactName
                ? { sha256: artifactSha256, sha512: artifactSha512, size: options.artifactBytes.length }
                : null,
    };

    let state: TUpdateState = options.initialState ?? 'Idle';
    let settingsTabOpen = false;
    let settingsPageOpen = false;
    let settingsSearch = '';
    let searchSelectedAll = false;
    let focus: 'editor' | 'search' | 'updates-primary' | 'modal' | 'none' = 'editor';
    let updatesModalOpen = false;
    let modalSelected = 0; // 0=Check, 1=Download, 2=Defer, 3=Skip, 4=Install, 5=Cancel, 6=Close
    let noteText = '2';
    let stageLocked = false;
    let draftVersion = 0;
    const keyLog: string[] = [];

    const writeDraft = () => {
        try {
            mkdirSync(options.docDir, { recursive: true });
            draftVersion += 1;
            const draftsFile = `drafts-${draftVersion}.json`;
            writeFileSync(
                join(options.docDir, draftsFile),
                JSON.stringify({
                    annotationRecovery: {
                        artifactId: 'document-drafts',
                        workingByteRevision: 'rev-1',
                        payload: {
                            version: 3,
                            drafts: [{ annotationId: options.noteAnnotation, kind: 'note', text: noteText }],
                            entities: [{ identity: { id: options.noteAnnotation }, kind: 'note', contents: noteText }],
                        },
                    },
                }),
            );
            writeFileSync(
                join(options.docDir, MANIFEST_NAME),
                JSON.stringify({
                    version: 1,
                    ext: 'pdf',
                    next: 2,
                    history: [],
                    destination: options.draftFile,
                    drafts: draftsFile,
                }),
            );
            return true;
        } catch {
            return false;
        }
    };

    const updatesSectionOnly = () => {
        const q = settingsSearch.trim().toLowerCase();
        return q === 'updates' || q === 'check for updates';
    };

    const performUpdateCommand = (command: 'Check' | 'Download' | 'Defer' | 'Skip' | 'Install' | 'Cancel') => {
        if (command === 'Check' && (state === 'Idle' || state === 'Available')) {
            state = 'Checking';
            requests.push({
                scheme: 'https',
                method: 'GET',
                path: PRIVATE_FEED_ROUTES.githubReleaseByTag + options.nextTag,
                status: 200,
            });
            state = 'Available';
            if (options.openUpdatesModalOnAvailable !== false) {
                updatesModalOpen = true;
                modalSelected = 0;
                focus = 'modal';
            }
            return;
        }
        if (command === 'Download' && state === 'Available') {
            updatesModalOpen = false;
            focus = 'none';
            state = 'Downloading';
            stageLocked = true;
            mkdirSync(options.stageDir, { recursive: true });
            writeFileSync(join(options.stageDir, '.lock'), '');
            requests.push({
                scheme: 'https',
                method: 'GET',
                path: `/downloads/${options.artifactName}`,
                status: 200,
            });
            requests.push({
                scheme: 'https',
                method: 'GET',
                path: PRIVATE_FEED_ROUTES.githubReleaseByTag + options.nextTag,
                status: 200,
            });
            writeFileSync(
                join(options.stageDir, 'stage.json'),
                JSON.stringify({
                    tag: options.nextTag.slice('next-'.length),
                    artifact: options.artifactName,
                    sha256: artifactSha256,
                    size: options.artifactBytes.length,
                }),
            );
            stageLocked = false;
            state = 'Ready';
            updatesModalOpen = true;
            modalSelected = 0;
            focus = 'modal';
            return;
        }
        if (command === 'Install' && state === 'Ready') {
            updatesModalOpen = false;
            focus = 'none';
            if (!writeDraft()) {
                state = 'Held';
            } else {
                state = 'Exiting';
            }
            return;
        }
        if (command === 'Cancel' && state === 'Held') {
            state = 'Ready';
            focus = 'none';
        }
    };

    const sendKey = (key: string) => {
        keyLog.push(key);
        if (updatesModalOpen) {
            if (key === 'escape') {
                updatesModalOpen = false;
                focus = 'none';
                return;
            }
            if (key === 'down') {
                modalSelected = (modalSelected + 1) % 7;
                return;
            }
            if (key === 'up') {
                modalSelected = (modalSelected + 6) % 7;
                return;
            }
            if (key === 'enter') {
                const commands = ['Check', 'Download', 'Defer', 'Skip', 'Install', 'Cancel'] as const;
                const cmd = commands[modalSelected];
                if (cmd) {
                    performUpdateCommand(cmd);
                } else {
                    updatesModalOpen = false;
                    focus = 'none';
                }
            }
            return;
        }

        if (key === 'settings') {
            if (!settingsTabOpen) {
                settingsTabOpen = true;
                settingsPageOpen = true;
                settingsSearch = '';
            } else if (!settingsPageOpen) {
                settingsPageOpen = true;
                settingsSearch = '';
            }
            searchSelectedAll = false;
            focus = 'search';
            return;
        }

        if (key === 'close') {
            // `may_close` blocks closing tabs while `!update::accepting(cx)` (State::Held).
            if (state === 'Held') {
                return;
            }
            if (settingsTabOpen) {
                settingsTabOpen = false;
                settingsPageOpen = false;
                focus = 'editor';
            }
            return;
        }

        if (key === 'escape' && settingsPageOpen) {
            if (focus === 'search' && settingsSearch.length > 0) {
                settingsSearch = '';
                searchSelectedAll = false;
            } else {
                settingsPageOpen = false;
                focus = 'none';
            }
            return;
        }

        if (focus === 'search') {
            if (key === 'select-all') {
                searchSelectedAll = true;
                return;
            }
            if (key === 'tab') {
                if (updatesSectionOnly() && state !== 'Checking' && state !== 'Downloading') {
                    focus = 'updates-primary';
                }
                return;
            }
            if (/^[a-z0-9]$/u.test(key)) {
                settingsSearch = searchSelectedAll ? key : settingsSearch + key;
                searchSelectedAll = false;
            }
            return;
        }

        if (focus === 'updates-primary' && key === 'enter') {
            if (state === 'Idle') {
                performUpdateCommand('Check');
            } else if (state === 'Available') {
                performUpdateCommand('Download');
            } else if (state === 'Ready') {
                performUpdateCommand('Install');
            } else if (state === 'Held') {
                performUpdateCommand('Cancel');
            }
            return;
        }

        if (focus === 'editor') {
            if (state === 'Held') {
                return;
            }
            if (key === 'space') {
                noteText += ' ';
                writeDraft();
            } else if (/^[0-9]$/u.test(key)) {
                noteText += key;
                writeDraft();
            }
        }
    };

    const reader = {
        profile: options.profileDir,
        stage: options.stageDir,
        keys: async (...names: string[]) => {
            for (const name of names) {
                sendKey(name);
            }
            return 4242;
        },
        stageIdle: async () => !stageLocked && existsSync(join(options.stageDir, '.lock')),
    } as unknown as TInstalledReader;

    return {
        feed,
        reader,
        keyLog,
        getState: () => state,
        getNoteText: () => noteText,
        getFocus: () => focus,
        writeDraft,
    };
}

describe('installed-update rehearsal driver (R14.2)', () => {
    it('keeps every rehearsal key mapped across Linux, macOS Swift, and Windows PowerShell drivers', () => {
        const readerSrc = readFileSync('scripts/release/rehearsal/installedReader.ts', 'utf8');
        const swiftSrc = readFileSync('scripts/release/rehearsal/installedWindow.swift', 'utf8');
        const psSrc = readFileSync('scripts/release/rehearsal/installedWindow.ps1', 'utf8');
        const upgradeSrc = readFileSync('scripts/release/rehearsal/installedUpgrade.ts', 'utf8');

        // Must never regress to the deleted Settings modal wrap-around sequence.
        expect(upgradeSrc).not.toContain("'settings', 'up', 'up', 'enter'");

        for (const key of [...new Set([...SETTINGS_UPDATES_ACTION, 'escape', 'close', 'down', 'up'])]) {
            expect(readerSrc, `installedReader.ts missing ${key}`).toMatch(new RegExp(`['"]?${key}['"]?\\s*:`, 'u'));
            expect(swiftSrc, `installedWindow.swift missing ${key}`).toContain(`"${key}":`);
            expect(psSrc, `installedWindow.ps1 missing ${key}`).toMatch(new RegExp(`['"]?${key}['"]?\\s*=`, 'u'));
        }
        // `select-all` must carry Cmd/Ctrl while plain filter letters and `tab` stay unmodified.
        expect(swiftSrc).toMatch(/\["settings",\s*"select-all"[^\]]*\]\.contains\(name\)\s*\?\s*\.maskCommand/u);
        expect(psSrc).toMatch(/@\('settings',\s*'select-all'/u);
    });

    it('stages a successor, cancels a held restart, and installs via Settings page instead of the deleted Settings modal', async () => {
        const dir = await createTestTemporaryDirectory('evb-r14-2-');
        const profileDir = join(dir, 'profile');
        const stageDir = join(dir, 'stage');
        const docDir = join(profileDir, 'document-store', DOCUMENTS_DIR, 'doc1');
        const sourceFile = join(dir, 'claim.pdf');
        writeFileSync(sourceFile, '%PDF-1.4\n');
        const nextTag = 'next-v0.0.1-nightly.20261221.3';
        const artifactName = 'EVB-Viewer-Next-0.0.1-nightly.20261221.3-x64-setup.exe';
        const model = createSettingsPageAppModel({
            profileDir,
            stageDir,
            docDir,
            draftFile: sourceFile,
            noteAnnotation: 'annot-1',
            nextTag,
            artifactName,
            artifactBytes: Buffer.from('signed-installer'),
        });
        expect(model.writeDraft()).toBe(true);

        // Negative control: the old Settings-dialog sequence cannot trigger Check on the Settings page.
        await model.reader.keys('settings', 'up', 'up', 'enter', 'enter');
        expect(model.feed.requests).toHaveLength(0);
        expect(model.getState()).toBe('Idle');
        await model.reader.keys('close');

        await stageSuccessor(model.reader, { platform: 'win32', arch: 'x64' }, model.feed, {
            tag: nextTag,
            version: '0.0.1-nightly.20261221.3',
            stage: stageDir,
        });
        expect(model.getState()).toBe('Ready');

        const text = await cancelFailedRestart(model.reader, sourceFile, '2', 'annot-1');
        expect(text).toBe('2 2 3');
        expect(model.getState()).toBe('Ready');
        expect(model.getFocus()).toBe('editor');

        await installStagedUpdate(model.reader);
        expect(model.getState()).toBe('Exiting');
    }, 15_000);

    it('falls back to Settings -> Updates -> Download when Panel::Updates did not open before the initial Down+Enter', async () => {
        const dir = await createTestTemporaryDirectory('evb-r14-2-fallback-');
        const profileDir = join(dir, 'profile');
        const stageDir = join(dir, 'stage');
        const docDir = join(profileDir, 'document-store', DOCUMENTS_DIR, 'doc1');
        const sourceFile = join(dir, 'claim.pdf');
        writeFileSync(sourceFile, '%PDF-1.4\n');
        const nextTag = 'next-v0.0.1-nightly.20261221.3';
        const artifactName = 'EVB-Viewer-Next-0.0.1-nightly.20261221.3-x64-setup.exe';
        const model = createSettingsPageAppModel({
            profileDir,
            stageDir,
            docDir,
            draftFile: sourceFile,
            noteAnnotation: 'annot-1',
            nextTag,
            artifactName,
            artifactBytes: Buffer.from('signed-installer'),
            openUpdatesModalOnAvailable: false,
        });

        await stageSuccessor(model.reader, { platform: 'win32', arch: 'x64' }, model.feed, {
            tag: nextTag,
            version: '0.0.1-nightly.20261221.3',
            stage: stageDir,
        });
        expect(model.getState()).toBe('Ready');
    }, 15_000);

    it('verifies non-empty fallback catalog withdrawal before all-withdrawn 503 in installedUpgrade', () => {
        const upgradeSrc = readFileSync('scripts/release/rehearsal/installedUpgrade.ts', 'utf8');
        expect(upgradeSrc).toContain('publishedNextTags: [candidate.tag, successor.tag]');
        expect(upgradeSrc).toContain('assert.equal(fallback.release.tag, candidate.tag)');
    });

    it.each(['win32', 'darwin'] as const)('saves the dirty PDF through ConfirmClose during a %s update', async (platform) => {
        const dir = await createTestTemporaryDirectory('evb-dirty-save-restart-');
        const sourceFile = join(dir, 'claim.pdf');
        const writePdfWithNotes = async (notes: ReadonlyArray<{ id: string; text: string }>) => {
            const pdf = await PDFDocument.create();
            const page = pdf.addPage([612, 792]);
            if (notes.length > 0) {
                const refs = notes.map((entry) =>
                    pdf.context.register(
                        pdf.context.obj({
                            Type: PDFName.of('Annot'),
                            Subtype: PDFName.of('Text'),
                            Rect: [40, 700, 64, 724],
                            NM: PDFString.of(entry.id),
                            Contents: PDFString.of(entry.text),
                        }),
                    ),
                );
                page.node.set(PDFName.of('Annots'), pdf.context.obj(refs));
            }
            writeFileSync(sourceFile, await pdf.save());
        };
        await writePdfWithNotes([{ id: 'note-1', text: '2 2 3' }]);
        const beforeHash = createHash('sha256').update(readFileSync(sourceFile)).digest('hex');

        let phase: 'idle' | 'confirm-close' | 'reopening' | 'exited' = 'idle';
        const keyLog: string[] = [];
        const pressedLabels: string[] = [];
        const reader = {
            profile: join(dir, 'profile'),
            stage: join(dir, 'stage'),
            keys: async (...names: string[]) => {
                keyLog.push(...names);
                if (platform === 'win32' && names.includes('enter')) {
                    phase = 'confirm-close';
                }
                return 4242;
            },
        } as unknown as TInstalledReader;

        let inspectAfterSave = 0;
        const probe: TA11yProbe = async (pid, mode) => {
            if (phase === 'idle') {
                if (mode === 'press-install') {
                    phase = 'confirm-close';
                }
                return {
                    pid,
                    alive: true,
                    dialogs: [],
                    updaterTexts: ['Install and Restart'],
                    installReady: true,
                    invoked: mode === 'press-install',
                    invokedButton: mode === 'press-install' ? 'Install and Restart' : null,
                    error: null,
                };
            }
            if (phase === 'exited') {
                return { pid, alive: false, dialogs: [], updaterTexts: [], invoked: false, invokedButton: null, error: null };
            }
            if (phase === 'reopening') {
                inspectAfterSave += 1;
                if (inspectAfterSave >= 2) {
                    phase = 'exited';
                    return { pid, alive: false, dialogs: [], updaterTexts: [], invoked: false, invokedButton: null, error: null };
                }
                return {
                    pid,
                    alive: true,
                    dialogs: [],
                    updaterTexts: ['Restarting to update...'],
                    invoked: false,
                    invokedButton: null,
                    error: null,
                };
            }
            // Intentionally place Discard changes BEFORE Save changes to prove button selection
            // never relies on positional key order and never hits Discard changes.
            const dialogs = [
                {
                    role: 'ControlType.Window',
                    name: 'Close window with unsaved changes?',
                    buttons: [
                        { role: 'ControlType.Button', name: 'Discard changes', enabled: true },
                        { role: 'ControlType.Button', name: 'Cancel', enabled: true },
                        { role: 'ControlType.Button', name: 'Save changes', enabled: true },
                    ],
                },
            ];
            if (mode === 'press-save') {
                pressedLabels.push('Save changes');
                await writePdfWithNotes([
                    { id: 'note-1', text: '2 2 3' },
                    { id: 'note-2', text: '4' },
                ]);
                phase = 'reopening';
                return {
                    pid,
                    alive: true,
                    dialogs,
                    updaterTexts: ['Preparing update...'],
                    invoked: true,
                    invokedButton: 'Save changes',
                    error: null,
                };
            }
            return {
                pid,
                alive: true,
                dialogs,
                updaterTexts: ['Preparing update...'],
                invoked: false,
                invokedButton: null,
                error: null,
            };
        };

        await installStagedUpdateWithDirtySave(reader, {
            platform,
            pid: 4242,
            file: sourceFile,
            beforeFingerprint: beforeHash,
            expectedNotes: [
                { annotation: 'note-1', kind: 'note', text: '2 2 3' },
                { annotation: 'note-2', kind: 'note', text: '4' },
            ],
            probe,
            timeoutMs: 5_000,
        });

        expect(pressedLabels).toEqual(['Save changes']);
        expect(keyLog).not.toContain('down');
        if (platform === 'darwin') {
            expect(keyLog).not.toContain('tab');
            expect(keyLog).not.toContain('enter');
        }
    });

    it('reports the visible macOS controls when Install never becomes ready', async () => {
        const errorLog = vi.spyOn(console, 'error').mockImplementation(() => {});
        const reader = { keys: async () => 4242 } as unknown as TInstalledReader;
        const probe: TA11yProbe = async (pid, mode) => {
            expect(mode).toBe('inspect');
            return {
                pid,
                alive: true,
                dialogs: [],
                updaterTexts: ['Check for Updates'],
                visibleElements: ['AXWindow', 'AXHeading Updates'],
                invoked: false,
                invokedButton: null,
                error: null,
            };
        };
        try {
            await expect(
                installStagedUpdateWithDirtySave(reader, {
                    platform: 'darwin',
                    pid: 4242,
                    file: 'unused.pdf',
                    beforeFingerprint: 'before',
                    expectedNotes: [],
                    probe,
                    timeoutMs: 0,
                }),
            ).rejects.toThrow('Timed out waiting for enabled Install and Restart button');
            expect(errorLog.mock.calls.flat().join(' ')).toContain('"phase":"wait-install-ready"');
            expect(errorLog.mock.calls.flat().join(' ')).toContain('AXHeading Updates');
        } finally {
            errorLog.mockRestore();
        }
    });

    it('fails immediately and logs dialog and updater state if Held appears after Save changes', async () => {
        const dir = await createTestTemporaryDirectory('evb-dirty-save-held-');
        const sourceFile = join(dir, 'claim.pdf');
        writeFileSync(sourceFile, '%PDF-1.4\n');
        const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
        try {
            let saved = false;
            const reader = {
                profile: join(dir, 'profile'),
                stage: join(dir, 'stage'),
                keys: async () => 4242,
            } as unknown as TInstalledReader;

            const probe: TA11yProbe = async (pid, mode) => {
                if (saved) {
                    return {
                        pid,
                        alive: true,
                        dialogs: [
                            { role: 'AXGroup:AXDialog', name: 'Updates', buttons: [{ role: 'AXButton', name: 'Cancel', enabled: true }] },
                        ],
                        updaterTexts: [
                            'Restart postponed',
                            'EVB Viewer stayed open because some open work could not be saved. Save your documents, then restart to update.',
                        ],
                        invoked: false,
                        invokedButton: null,
                        error: null,
                    };
                }
                const dialogs = [
                    {
                        role: 'AXGroup:AXDialog',
                        name: 'Close window with unsaved changes?',
                        buttons: [
                            { role: 'AXButton', name: 'Cancel', enabled: true },
                            { role: 'AXButton', name: 'Save changes', enabled: true },
                            { role: 'AXButton', name: 'Discard changes', enabled: true },
                        ],
                    },
                ];
                if (mode === 'press-install') {
                    return {
                        pid,
                        alive: true,
                        dialogs: [],
                        updaterTexts: [],
                        invoked: true,
                        invokedButton: 'Install and Restart',
                        error: null,
                    };
                }
                if (mode === 'press-save') {
                    saved = true;
                    return {
                        pid,
                        alive: true,
                        dialogs,
                        updaterTexts: ['Preparing update...'],
                        invoked: true,
                        invokedButton: 'Save changes',
                        error: null,
                    };
                }
                return {
                    pid,
                    alive: true,
                    dialogs,
                    updaterTexts: ['Preparing update...'],
                    installReady: true,
                    invoked: false,
                    invokedButton: null,
                    error: null,
                };
            };

            await expect(
                installStagedUpdateWithDirtySave(reader, {
                    platform: 'darwin',
                    pid: 4242,
                    file: sourceFile,
                    beforeFingerprint: 'before',
                    expectedNotes: [],
                    probe,
                    timeoutMs: 3_000,
                }),
            ).rejects.toThrow(/Updater entered Held state/u);

            const logged = errSpy.mock.calls.map((args) => args.join(' ')).join('\n');
            expect(logged).toContain('Dirty-tab update restart failure diagnostics:');
            expect(logged).toContain('EVB Viewer stayed open');
            expect(logged).toContain('Updates');
        } finally {
            errSpy.mockRestore();
        }
    });

    it('keeps composing-note cancelFailedRestart and exercises dirty-tab save-and-restart on direct platforms', () => {
        const upgradeSrc = readFileSync('scripts/release/rehearsal/installedUpgrade.ts', 'utf8');
        expect(upgradeSrc).toContain('cancelFailedRestart(reader, source, firstText, note.annotation)');
        expect(upgradeSrc).toContain('installStagedUpdateWithDirtySave(reader, {');
        expect(upgradeSrc).not.toMatch(
            /if \(direct\) \{\s*reader\.start\(source\);\s*await opened\(reader, candidate\.version, source\);\s*await reader\.keys\('close'\);/u,
        );
    });
});

describe('a11ySnapshotSchema', () => {
    const base = {
        pid: 1,
        alive: true,
        dialogs: [],
        updaterTexts: [],
        invoked: false,
    };

    it('reads the omitted keys of the macOS probe like the nulls of the Windows probe', () => {
        const windows = {
            ...base,
            invokedButton: null,
            error: null,
        };
        expect(v.parse(a11ySnapshotSchema, base)).toEqual(windows);
        expect(v.parse(a11ySnapshotSchema, windows)).toEqual(windows);
    });
});
