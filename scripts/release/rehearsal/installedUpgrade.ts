/** Install, update, interrupt and repair Next on a disposable runner.
 * The verified installers and isolated HTTPS feed never leave the job. */
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { mkdir, realpath, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { PDFDocument, rgb } from 'pdf-lib';
import * as v from 'valibot';
import { readRecentFiles, seedReturningAccount, type TAccountModels } from './installedAccount';
import { checkLegacyProxy } from './installedMcp';
import { fingerprint, seedElectronProfile, waitForComposition, withBlockedDraftWrites } from './installedProfile';
import { continueDraft, opened, painted, readRecord, saveAndQuit, savedNotes } from './installedProof';
import { installedReader, type TInstalledReader, waitUntil } from './installedReader';
import { checkWindowsNamesake, checkWindowsRefusal } from './installedWindowsHold';
import type { INativeTarget } from '../nativeArtifacts';
import { installerFiles, PRIVATE_FEED_ROUTES } from './privateFeedRoutes';
import type { IPrivateFeedHandle } from './privateUpdateFeed';

interface ILeg {
    readonly tag: string;
    readonly version: string;
    readonly stage: string;
}

const firstText = '2';

// Settings opens as a tab page with focus in its search input (Track D #2835).
// Replacing the filter with "updates" isolates the Updates section so one Tab
// reaches its primary action button (Check in Idle, Download in Available,
// Install in Ready, Cancel in Held).
export const SETTINGS_UPDATES_ACTION = ['settings', 'select-all', 'u', 'p', 'd', 'a', 't', 'e', 's', 'tab', 'enter'] as const;

export async function installStagedUpdate(reader: TInstalledReader) {
    // Dismiss Panel::Updates if manual staging opened it, then trigger Install
    // via Settings -> Updates -> Install and Restart.
    await reader.keys('escape', ...SETTINGS_UPDATES_ACTION);
}

type TStageFeed = Pick<IPrivateFeedHandle, 'requests' | 'setPolicy' | 'asset'>;

function offered(feed: TStageFeed, leg: ILeg) {
    feed.setPolicy({ activeNextTag: leg.tag, publishedNextTags: null, withdrawnTags: [] });
    return feed.requests.length;
}

async function installLocal(reader: TInstalledReader, target: INativeTarget, feed: IPrivateFeedHandle, leg: ILeg) {
    const { primary } = installerFiles(target, leg.tag);
    const digest = feed.asset(leg.tag, primary);
    assert.ok(digest);
    await reader.install(join(leg.stage, primary), digest.sha256, leg.version);
    await reader.verifyNative(leg.version);
}

function requested(feed: TStageFeed, since: number, scheme: 'http' | 'https', name: string) {
    return feed.requests
        .slice(since)
        .some(
            (event) =>
                event.scheme === scheme && event.method === 'GET' && event.status === 200 && event.path.split('?')[0]?.endsWith('/' + name),
        );
}

export async function stageSuccessor(reader: TInstalledReader, target: INativeTarget, feed: TStageFeed, next: ILeg) {
    assert.ok(reader.stage);
    const { primary, other } = installerFiles(target, next.tag);
    const name = target.platform === 'darwin' ? other[0] : primary;
    assert.ok(name);
    const bytes = feed.asset(next.tag, name);
    assert.ok(bytes);
    const cursor = offered(feed, next);
    const releases = () =>
        feed.requests
            .slice(cursor)
            .filter(
                (request) =>
                    request.scheme === 'https' &&
                    request.status === 200 &&
                    request.path === PRIVATE_FEED_ROUTES.githubReleaseByTag + next.tag,
            ).length;
    await reader.keys(...SETTINGS_UPDATES_ACTION);
    await waitUntil('native eligibility and release metadata', async () => releases() > 0, 30_000);
    const receipt = join(reader.stage, 'stage.json');
    const lock = join(reader.stage, '.lock');
    const reuse = existsSync(receipt);
    // Manual check opens Panel::Updates on row 0 (Check) once Available settles.
    // Row 1 is Download; triggering it closes the modal so later idle ticks are inert.
    await delay(1_000);
    await reader.keys('down', 'enter');
    let retry = Date.now() + 3_000;
    await waitUntil(
        'verified successor stage',
        async () => {
            const downloadStarted = reuse
                ? releases() >= 2 || !(await reader.stageIdle())
                : requested(feed, cursor, 'https', name) || releases() >= 2 || existsSync(lock);
            if (!downloadStarted && Date.now() >= retry) {
                // If Panel::Updates opened after the initial Down+Enter, dismiss it
                // and trigger Download directly from Settings -> Updates.
                await reader.keys('escape', ...SETTINGS_UPDATES_ACTION);
                retry = Date.now() + 3_000;
            }
            // stage.json is written before the second eligibility check and
            // the publisher verification. It can survive a previous launch.
            if (releases() < 2 || !(await reader.stageIdle())) {
                return false;
            }
            const raw = await readRecord(receipt);
            if (!raw) {
                return false;
            }
            const stage = v.parse(v.object({ tag: v.string(), artifact: v.string(), sha256: v.string(), size: v.number() }), raw);
            assert.deepEqual(stage, { tag: next.tag.slice('next-'.length), artifact: name, sha256: bytes.sha256, size: bytes.size });
            return true;
        },
        120_000,
    );
    if (!reuse) {
        assert.ok(requested(feed, cursor, 'https', name));
    }
    // Allow Event::Ready to finish opening Panel::Updates on the UI thread before callers continue.
    await delay(800);
    console.log('Native client verified the private successor', next.tag, name, bytes.sha256);
}

export async function cancelFailedRestart(reader: TInstalledReader, file: string, expected: string, annotation: string) {
    const original = await fingerprint(file);
    const draft = await waitForComposition(reader.profile, file, expected);
    assert.equal(draft.annotation, annotation);
    const pid = await reader.keys();
    assert.ok(pid);
    // Dismiss Panel::Updates and close the Settings tab so focus returns to the note editor.
    await reader.keys('escape', 'close');
    await withBlockedDraftWrites(draft.directory, async () => {
        await reader.keys('end', 'space', '2');
        // Open Settings -> Updates and trigger Install, which holds on the blocked draft write.
        await reader.keys(...SETTINGS_UPDATES_ACTION);
        await delay(800);
        // Settings remains reachable while State::Held; trigger Cancel, then close the Settings
        // tab. Closing the tab is blocked by may_close until Cancel clears State::Held, so only
        // a live Cancel returns keyboard focus to the same note editor.
        await reader.keys(...SETTINGS_UPDATES_ACTION);
        await reader.keys('close');
    });
    assert.deepEqual(await waitForComposition(reader.profile, file, expected), draft);
    await reader.keys('end', 'space', '3');
    const text = expected + ' 2 3';
    assert.equal((await waitForComposition(reader.profile, file, text)).annotation, annotation);
    assert.equal(await reader.keys(), pid);
    assert.equal(existsSync(join(reader.profile, 'update-health.json')), false);
    assert.equal(await fingerprint(file), original);
    console.log('Cancelled after a blocked checkpoint. The same editor retained both edits and no install attempt was charged.');
    return text;
}

async function document(directory: string, label: string, markPage = false) {
    const file = join(directory, 'claim #1.pdf');
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([612, 792]);
    page.drawText(label, { x: 40, y: 730, size: 16 });
    if (markPage) {
        // Only the PDF we edit has this mark. installedWindow.c looks for
        // it away from the note editor, including after interrupted recovery.
        page.drawRectangle({ x: 420, y: 690, width: 36, height: 36, color: rgb(1, 0, 1) });
    }
    await writeFile(file, await pdf.save(), { flag: 'wx' });
    return realpath(file);
}

// Use never-opened files so neither a restored tab nor a stale recent entry
// can stand in for delivery of the launch request. Both starts are cold.
async function checkMacColdStarts(reader: TInstalledReader, directory: string) {
    for (const route of ['argv', 'open-file']) {
        await reader.stopped();
        const folder = join(directory, route);
        await mkdir(folder);
        const source = await document(folder, 'Cold start ' + route);
        const original = await fingerprint(source);
        assert.ok(!(await readRecentFiles(reader.profile)).some((entry) => entry.originalPath === source));
        if (route === 'argv') {
            reader.start(source);
        } else {
            await reader.openFile(source);
        }
        await waitUntil('native macOS cold ' + route, async () => (await readRecentFiles(reader.profile))[0]?.originalPath === source);
        await reader.keys('quit');
        await reader.stopped();
        assert.equal(await fingerprint(source), original);
        console.log('Native macOS cold start opened the requested PDF', route);
    }
}

export async function exerciseInstalledUpdates(
    target: INativeTarget,
    directory: string,
    feed: IPrivateFeedHandle,
    builds: readonly ILeg[],
    models: TAccountModels,
) {
    const [candidate, successor, repair] = builds;
    assert.ok(candidate && successor && repair);
    const reader = await installedReader(directory, target);
    const verifyElectron = await seedElectronProfile(reader.profile);
    const earlier = join(directory, 'earlier');
    await mkdir(earlier);
    const verifyAccount = await seedReturningAccount(reader.profile, await document(earlier, 'Previous document'), models);
    const source = await document(directory, 'Private upgrade check', target.platform === 'linux');
    const verifyProfiles = async (version: string) => {
        await verifyAccount();
        await verifyElectron();
        console.log('Preserved settings, recent PDF, pending provider, heb and fra models and separate Electron profile', version);
    };
    const original = await fingerprint(source);
    const direct = target.platform !== 'linux';
    const start = feed.requests.length;
    try {
        offered(feed, candidate);
        await installLocal(reader, target, feed, candidate);
        reader.start(source);
        await opened(reader, candidate.version, source);
        await reader.keys('note', 'place', firstText);
        const note = await waitForComposition(reader.profile, source, firstText);
        await verifyProfiles(candidate.version);
        let text = firstText + ' 2';
        if (direct) {
            await stageSuccessor(reader, target, feed, successor);
            text = await cancelFailedRestart(reader, source, firstText, note.annotation);
        } else {
            await continueDraft(reader, source, note.annotation, firstText, '2');
        }
        assert.equal(await fingerprint(source), original);
        assert.equal(note.kind, 'note');
        const saved = { annotation: note.annotation, kind: note.kind, text };
        const { primary } = installerFiles(target, successor.tag);
        const bytes = feed.asset(successor.tag, primary);
        assert.ok(bytes);
        const installer = join(successor.stage, primary);
        if (target.platform === 'win32') {
            await checkWindowsRefusal(reader, installer, bytes.sha256, candidate.version);
        }
        await saveAndQuit(reader, source, [saved]);
        const published = await fingerprint(source);
        if (target.platform === 'win32') {
            await checkWindowsNamesake(reader, directory, installer, bytes.sha256, candidate.version);
        }
        if (direct) {
            reader.start(source);
            await opened(reader, candidate.version, source);
            await reader.keys('close');
            await delay(800);
            await stageSuccessor(reader, target, feed, successor);
            const previous = await reader.keys();
            assert.ok(previous);
            await installStagedUpdate(reader);
            await opened(reader, successor.version, undefined, previous);
            console.log('Native updater relaunched without installer input', successor.version);
            // The installed launcher owns restart. Forward the PDF to the
            // new reader, then require real paint and a clean second start.
            reader.start(source);
            await painted(reader, successor.version, 1);
            await reader.keys('quit');
            await reader.stopped();
            reader.start(source);
            await painted(reader, successor.version, 2);
        } else {
            offered(feed, successor);
            await installLocal(reader, target, feed, successor);
            reader.start(source);
            await opened(reader, successor.version, source);
        }
        await verifyProfiles(successor.version);
        if (direct) {
            await delay(1_000);
        }
        await reader.keys('note', 'place', '3');
        const second = await waitForComposition(reader.profile, source, '3');
        assert.equal(second.kind, 'note');
        assert.notEqual(second.annotation, note.annotation);
        assert.equal(await fingerprint(source), published);
        await reader.interrupt();
        // Withdraw only `successor` while leaving the earlier `candidate` published in the
        // catalog: Landing must fall back to `candidate` instead of offering `successor` or `repair`.
        feed.setPolicy({
            activeNextTag: null,
            publishedNextTags: [candidate.tag, successor.tag],
            withdrawnTags: [successor.tag],
        });
        const fallbackResponse = await fetch(feed.httpsOrigin + PRIVATE_FEED_ROUTES.landingNext, {
            signal: AbortSignal.timeout(15_000),
        });
        assert.equal(fallbackResponse.status, 200);
        const fallback = v.parse(v.object({ release: v.object({ tag: v.string() }) }), await fallbackResponse.json());
        assert.equal(fallback.release.tag, candidate.tag);
        // When no non-withdrawn Next release remains, Landing refuses with 503.
        feed.setPolicy({ activeNextTag: null, publishedNextTags: null, withdrawnTags: [successor.tag] });
        const response = await fetch(feed.httpsOrigin + PRIVATE_FEED_ROUTES.landingNext, {
            signal: AbortSignal.timeout(15_000),
        });
        assert.equal(response.status, 503);
        await response.arrayBuffer();
        await reader.disable();
        // The higher package was admitted and pinned before withdrawal.
        // Neither the failed executable nor a functioning feed is needed.
        await installLocal(reader, target, feed, repair);
        reader.start();
        await opened(reader, repair.version);
        await verifyProfiles(repair.version);
        if (direct) {
            await delay(1_000);
        }
        assert.equal(await fingerprint(source), published);
        await continueDraft(reader, source, second.annotation, '3', '4');
        await saveAndQuit(reader, source, [saved, { annotation: second.annotation, kind: second.kind, text: '3 4' }]);
        const repaired = await fingerprint(source);
        if (target.platform === 'darwin') {
            await checkMacColdStarts(reader, directory);
        }
        await checkLegacyProxy(reader.executable, reader.asar);
        await reader.uninstall();
        await verifyProfiles('uninstalled');
        assert.equal(await fingerprint(source), repaired);
        assert.equal((await savedNotes(source)).length, 2);
        console.log('Electron settings and Local Storage unchanged through Next installation, upgrade, repair and removal.');
        console.log(
            JSON.stringify({
                installed: target,
                versions: builds.map((leg) => leg.version),
                source: original,
                published,
                repaired,
                notes: 2,
                kinds: [note.kind, second.kind],
            }),
        );
    } catch (error) {
        await reader.captureFailure().catch(() => console.warn('Failed to capture rehearsal diagnostics'));
        throw error;
    } finally {
        const requests = feed.requests
            .slice(start)
            .map(({ method, path, scheme, status }) => ({ method, path: path.split('?')[0], scheme, status }));
        console.log(JSON.stringify({ installedRequests: requests.slice(-60) }));
    }
}
