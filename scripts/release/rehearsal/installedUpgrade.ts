/** U3. Runs after the delivery checks, with their actual signed installer
 * bytes and the same private listeners. No test package leaves this job. */
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { mkdir, realpath, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { PDFDocument } from 'pdf-lib';
import * as v from 'valibot';
import { readRecentFiles, seedReturningAccount, type TAccountModels } from './installedAccount';
import { downloadCandidate, installCandidate, setRendererPreferences, typeComposition, withInstalledElectron } from './installedElectron';
import { checkLegacyProxy } from './installedMcp';
import type { packagePredecessor } from './installedPredecessor';
import { fingerprint, rendererFiles, seedNextProfile, waitForComposition, withBlockedDraftWrites } from './installedProfile';
import { continueDraft, inspected, painted, readRecord, saveAndQuit, savedNotes } from './installedProof';
import { finishElectronWizard, installedReader, type TInstalledReader, waitUntil } from './installedReader';
import { checkWindowsRefusal } from './installedWindowsHold';
import { installerFiles, type INativeTarget } from './nativeMatrix';
import { type IPrivateFeedHandle, PRIVATE_FEED_ROUTES } from './privateUpdateFeed';

interface ILeg {
    readonly tag: string;
    readonly version: string;
    readonly stage: string;
}

const firstText = 'Nightly note 637';

function offered(feed: IPrivateFeedHandle, leg: ILeg) {
    feed.setPolicy({ activeNightlyTag: leg.tag, withdrawnTags: [] });
    return feed.requests.length;
}

async function installLocal(reader: TInstalledReader, target: INativeTarget, feed: IPrivateFeedHandle, leg: ILeg) {
    const { primary } = installerFiles(target, leg.tag);
    const digest = feed.asset(leg.tag, primary);
    assert.ok(digest);
    await reader.install(join(leg.stage, primary), digest.sha256, leg.version);
    await reader.verifyNative(leg.version);
}

function requested(feed: IPrivateFeedHandle, since: number, scheme: 'http' | 'https', name: string) {
    return feed.requests
        .slice(since)
        .some(
            (event) =>
                event.scheme === scheme && event.method === 'GET' && event.status === 200 && event.path.split('?')[0]?.endsWith('/' + name),
        );
}

async function stageSuccessor(reader: TInstalledReader, target: INativeTarget, feed: IPrivateFeedHandle, next: ILeg) {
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
    // Settings starts on Language. Move back over Close to Updates, then Check.
    await reader.keys('settings', 'up', 'up', 'enter', 'enter');
    await waitUntil('native eligibility and release metadata', async () => releases() > 0, 30_000);
    const receipt = join(reader.stage, 'stage.json');
    const reuse = existsSync(receipt);
    await reader.keys('down', 'down');
    // Enter remains on Download. It is inert while the check or download is
    // running and cannot turn into consent to install.
    let retry = 0;
    await waitUntil(
        'verified successor stage',
        async () => {
            if (Date.now() >= retry) {
                await reader.keys('enter');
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
            assert.deepEqual(stage, { tag: next.tag, artifact: name, sha256: bytes.sha256, size: bytes.size });
            return true;
        },
        120_000,
    );
    if (!reuse) {
        assert.ok(requested(feed, cursor, 'https', name));
    }
    console.log('Native client verified the private successor', next.tag, name, bytes.sha256);
}

async function cancelFailedRestart(reader: TInstalledReader, file: string, expected: string, annotation: string) {
    const original = await fingerprint(file);
    const draft = await waitForComposition(reader.profile, file, expected);
    assert.equal(draft.annotation, annotation);
    const pid = await reader.keys();
    assert.ok(pid);
    await reader.keys('escape');
    await withBlockedDraftWrites(draft.directory, async () => {
        await reader.keys('end', 'space', '2');
        await reader.keys('settings', 'up', 'up', 'enter');
        // Install, then Cancel. There is deliberately no Escape after this:
        // only a live Cancel can return keyboard focus to the same editor.
        await reader.keys('down', 'down', 'down', 'down', 'enter');
        await reader.keys('down', 'enter');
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

async function document(directory: string, label: string) {
    const file = join(directory, 'claim #1.pdf');
    const pdf = await PDFDocument.create();
    pdf.addPage([612, 792]).drawText(label, { x: 40, y: 730, size: 16 });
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
    predecessor: Awaited<ReturnType<typeof packagePredecessor>>,
    models: TAccountModels,
) {
    const [candidate, successor, repair] = builds;
    assert.ok(candidate && successor && repair);
    const reader = await installedReader(directory, target);
    const verifyNext = await seedNextProfile(reader.profile);
    const earlier = join(directory, 'earlier');
    await mkdir(earlier);
    const verifyAccount = await seedReturningAccount(reader.profile, await document(earlier, 'Previous document'), models);
    const source = await document(directory, 'Private upgrade check');
    const verifyProfiles = async (version: string) => {
        await verifyAccount();
        await verifyNext();
        console.log('Preserved settings, recent PDF, pending provider, heb and fra models and separate Next profile', version);
    };
    const original = await fingerprint(source);
    const direct = target.platform !== 'linux';
    const start = feed.requests.length;
    try {
        await reader.install(predecessor.installer, predecessor.installerSha256, predecessor.version);
        assert.equal(await fingerprint(reader.asar), predecessor.asar);
        await checkLegacyProxy(reader.executable, reader.asar);
        const cursor = offered(feed, candidate);
        const note = await withInstalledElectron(reader, source, async (page, quit) => {
            await setRendererPreferences(page);
            if (direct) {
                await downloadCandidate(page, candidate.version);
                const { primary, other } = installerFiles(target, candidate.tag);
                const installer = target.platform === 'darwin' ? other[0] : primary;
                assert.ok(installer && requested(feed, cursor, 'http', installer), 'Missing legacy installer GET');
            }
            const draft = await typeComposition(page, reader.profile, source, firstText);
            await verifyProfiles(predecessor.version);
            if (direct) {
                await installCandidate(page, quit);
            }
            return draft;
        });
        const originalRenderer = await rendererFiles(reader.profile);
        if (target.platform === 'win32') {
            const { primary } = installerFiles(target, candidate.tag);
            const digest = feed.asset(candidate.tag, primary);
            assert.ok(digest);
            await finishElectronWizard(reader.executable, candidate.version, digest.sha256);
        } else if (target.platform === 'darwin') {
            await reader.expectShipItLaunch(candidate.version);
        } else {
            await installLocal(reader, target, feed, candidate);
            reader.start();
        }
        await inspected(reader, candidate.version, 1);
        await verifyProfiles(candidate.version);
        let text = firstText + ' 2';
        if (direct) {
            await painted(reader, candidate.version, 1);
            await stageSuccessor(reader, target, feed, successor);
            text = await cancelFailedRestart(reader, source, firstText, note.annotation);
        } else {
            await continueDraft(reader, source, note.annotation, firstText, '2');
        }
        assert.equal(await fingerprint(source), original);
        assert.equal(note.kind, 'text-box');
        const saved = { annotation: note.annotation, kind: note.kind, text };
        await saveAndQuit(reader, source, [saved]);
        const published = await fingerprint(source);
        if (target.platform === 'win32') {
            const { primary } = installerFiles(target, successor.tag);
            const bytes = feed.asset(successor.tag, primary);
            assert.ok(bytes);
            await checkWindowsRefusal(reader, directory, join(successor.stage, primary), bytes.sha256, candidate.version);
        } else {
            await checkLegacyProxy(reader.executable, reader.asar);
        }
        if (direct) {
            reader.start(source);
            await painted(reader, candidate.version, 2);
            await reader.keys('close');
            await delay(800);
            await stageSuccessor(reader, target, feed, successor);
            await reader.keys('down', 'down', 'enter');
            await inspected(reader, successor.version, 0);
            console.log('Native updater relaunched without installer input', successor.version);
            // The installed launcher owns restart. Forward a document only
            // after the relaunched process has inspected the empty session.
            reader.start(source);
            await painted(reader, successor.version, 1);
        } else {
            offered(feed, successor);
            await installLocal(reader, target, feed, successor);
            // The preceding clean quit retired the window checkpoint.
            reader.start(source);
            await inspected(reader, successor.version, 0);
        }
        await verifyProfiles(successor.version);
        await delay(1_000);
        await reader.keys('note', 'place', '3');
        // Quick Note creates a FreeText label in the pilot and a sticky
        // note once the annotation tools ship. Pin the type before the crash.
        const second = await waitForComposition(reader.profile, source, '3');
        assert.notEqual(second.annotation, note.annotation);
        assert.equal(await fingerprint(source), published);
        await reader.interrupt();
        feed.setPolicy({ activeNightlyTag: null, withdrawnTags: [successor.tag] });
        const response = await fetch(feed.httpsOrigin + PRIVATE_FEED_ROUTES.landingLatest + '?channel=nightly', {
            signal: AbortSignal.timeout(15_000),
        });
        assert.equal(response.status, 503);
        await response.arrayBuffer();
        await reader.disable();
        // The higher package was admitted and pinned before withdrawal.
        // Neither the failed executable nor a functioning feed is needed.
        await installLocal(reader, target, feed, repair);
        reader.start();
        await inspected(reader, repair.version, 1);
        await verifyProfiles(repair.version);
        await delay(1_000);
        assert.equal(await fingerprint(source), published);
        await continueDraft(reader, source, second.annotation, '3', '4');
        await saveAndQuit(reader, source, [saved, { annotation: second.annotation, kind: second.kind, text: '3 4' }]);
        const repaired = await fingerprint(source);
        await checkLegacyProxy(reader.executable, reader.asar);
        if (target.platform === 'darwin') {
            await checkMacColdStarts(reader, directory);
        }
        await reader.uninstall();
        await verifyProfiles('uninstalled');
        assert.equal(await fingerprint(source), repaired);
        assert.equal((await savedNotes(source)).length, 2);
        assert.deepEqual(await rendererFiles(reader.profile), originalRenderer);
        console.log('Assistant selection and favourites excluded. Electron Local Storage bytes unchanged through repair.');
        console.log(
            JSON.stringify({
                installed: target,
                versions: [predecessor.version, ...builds.map((leg) => leg.version)],
                source: original,
                published,
                repaired,
                notes: 2,
                kinds: [note.kind, second.kind],
            }),
        );
    } finally {
        const requests = feed.requests
            .slice(start)
            .map(({ method, path, scheme, status }) => ({ method, path: path.split('?')[0], scheme, status }));
        console.log(JSON.stringify({ installedRequests: requests.slice(-60) }));
    }
}
