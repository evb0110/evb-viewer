import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { DOCUMENTS_DIR, MANIFEST_NAME } from '@document-store/manifest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import {
    cancelFailedRestart,
    installStagedUpdate,
    SETTINGS_UPDATES_ACTION,
    stageSuccessor,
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
});
