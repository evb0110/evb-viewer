import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, readdir, realpath, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { PDFDocument, rgb } from 'pdf-lib';
import * as v from 'valibot';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { compareSemverTags } from '../../../../packages/contracts/releaseChannels.mjs';
import { fingerprint, waitForCheckpoint, waitForComposition } from '../installedProfile';
import { savedNotes } from '../installedProof';
import { waitUntil } from '../installedReader';
import { freshAccount, install, mac, profile, retireMac, stage, states, verifyInstalled, windows } from './packages';
import { finish, plan, type TRoute, verifiedStage } from './plan';
import { reader, type TReader } from './reader';

const preferences = join(profile, 'settings.json');
const choices = {
    authorName: 'Installed reader',
    theme: 'dark',
    locale: 'en',
    usageCountEnabled: false,
    suppressDefaultViewerPrompt: true,
} as const;
async function checkSettings(nightly: boolean) {
    const settings = v.parse(v.record(v.string(), v.unknown()), JSON.parse(await readFile(preferences, 'utf8')));
    for (const [key, value] of Object.entries(choices)) {
        assert.equal(settings[key], value, key + ' was lost');
    }
    assert.equal(settings.updateChannel, nightly ? 'nightly' : 'stable');
}

async function document(directory: string, name: string) {
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([612, 792]);
    page.drawText(name, { x: 40, y: 730, size: 16 });
    page.drawRectangle({ x: 420, y: 690, width: 36, height: 36, color: rgb(1, 0, 1) });
    const path = join(directory, name + '.pdf');
    await writeFile(path, await pdf.save(), { flag: 'wx' });
    return realpath(path);
}

async function edit(app: TReader, source: string, text: '2' | '3') {
    await app.tab(basename(source));
    const hash = await fingerprint(source);
    await app.keys('note', 'place', text);
    // The locks of saved files lie beside the one store of this account.
    const [folder, ...others] = (await readdir(states)).filter((name) => name.startsWith('evb-viewer-'));
    assert.ok(folder && !others.length);
    const store = join(states, folder);
    const { annotation, kind } = await waitForComposition(store, source, text);
    assert.equal(kind, 'note');
    const note = { annotation, kind, text };
    await app.keys('commit');
    await waitForCheckpoint(store, source, note);
    async function kept() {
        assert.equal(await fingerprint(source), hash, 'Original changed before Save');
        await waitForCheckpoint(store, source, note);
        await app.act(`see:${basename(source)}, Unsaved changes`);
    }
    async function save() {
        await app.tab(basename(source));
        await app.keys('save');
        await waitUntil('PDF publication', async () => (await fingerprint(source)) !== hash);
        assert.deepEqual(await savedNotes(source), [note]);
    }
    async function reopened() {
        await app.tab(basename(source));
        assert.deepEqual(await savedNotes(source), [note]);
    }
    return { kept, save, reopened };
}

async function diagnose(route: TRoute) {
    const expected = (route.nightly ? 'native-v' : 'v') + route.to.version;
    const repo = 'evb0110/evb-viewer';
    const checks = [
        'https://evb-viewer.com/api/releases/latest',
        ...(mac ? ['https://evb-viewer.com/api/releases/native-nightly?platform=mac'] : []),
        'https://api.github.com/repos/' + repo + '/releases/tags/' + expected,
    ];
    if (mac) {
        checks.push(
            'https://github.com/' +
                repo +
                '/releases/download/' +
                expected +
                '/' +
                (route.nightly ? 'native-nightly' : 'latest') +
                '-mac.yml',
        );
    }
    await Promise.all(
        checks.map(async (url) => {
            try {
                const reply = await fetch(url, {
                    signal: AbortSignal.timeout(15_000),
                    headers: { 'user-agent': 'EVB-Viewer-Next-Updater/0.1.0' },
                });
                const body = await reply.text();
                // Keep the status even when a gateway answered with HTML instead of a release.
                const tag = /"(?:tag|tag_name)"\s*:\s*"((?:native-)?v[0-9.a-z-]{1,80})"/u.exec(body)?.[1];
                console.log(
                    'Unauthenticated HTTP probe',
                    url,
                    reply.status,
                    'bytes',
                    Buffer.byteLength(body),
                    'release tag',
                    tag ?? 'absent',
                    'redirected',
                    reply.redirected,
                    'quota remaining',
                    reply.headers.get('x-ratelimit-remaining'),
                    'reset',
                    reply.headers.get('x-ratelimit-reset'),
                );
            } catch {
                console.log('HTTP transport failed', url);
            }
        }),
    );
}

async function exercise(app: TReader, route: TRoute, directory: string) {
    const { from, to, automatic, nightly } = route;
    console.log(route.name, from.version, 'to', to.version);
    const prefix = automatic ? 'first-' : 'next-';
    const files = await Promise.all([document(directory, prefix + 'left'), document(directory, prefix + 'right')]);
    if (automatic) {
        assert.ok(!existsSync(join(stage, 'stage.json')), 'Unexpected pre-existing stage');
    }
    const old = await app.launch(files);
    const edits = [await edit(app, files[0], '2'), await edit(app, files[1], '3')];
    async function preserved() {
        await checkSettings(nightly);
        for (const edit of edits) {
            await edit.kept();
        }
    }
    await app.settings(nightly && !automatic);
    if (automatic && nightly) {
        await app.act('press:Get Nightly versions');
        await app.act('choice:1');
    }
    await app.keys('close');
    await preserved();
    assert.equal(await app.pid(), old.pid);
    let next;
    if (automatic) {
        const ready = `Version ${to.version} is ready. Click to install and restart.`;
        let restart = ready;
        // Only published readers through 0.2.4 use dialogs. The synthetic 0.1.999 runs candidate code.
        if (from.version !== '0.1.999' && compareSemverTags('v' + from.version, 'v0.2.4') <= 0) {
            const download = `press:Update ${to.version} is available. Click to download.` as const;
            if (nightly) {
                await app.act(download, 70_000);
            } else if (await app.act('press:Check for Updates', windows ? 180_000 : 25_000, download)) {
                await app.act(`see:Version ${to.version} is available`, 70_000);
                await app.act('press:Download');
            }
            // Download closes the old dialog. Open it again so the install action outlives the toast.
            await app.act(`press:${ready}`, 300_000);
            restart = 'Install and Restart';
        } else if (!nightly) {
            // The two-minute automatic check may already be downloading or ready.
            await app.act('press:Check for Updates', 300_000, `see:${ready}`);
        }
        await app.act(`see:${restart}`, 300_000);
        await verifiedStage(stage, to, windows);
        await preserved();
        next = await app.restart(old, restart);
    } else {
        assert.ok(old.kill('SIGKILL'), 'Could not interrupt the outgoing reader');
        await app.stopped(old);
        await install(to, directory);
        next = await app.launch([]);
    }
    const nextPid = typeof next === 'number' ? next : next.pid;
    assert.notEqual(nextPid, old.pid);
    await verifyInstalled(to, directory);
    await preserved();
    for (const edit of edits) {
        await edit.save();
    }
    await app.keys('quit');
    await app.stopped(next);
    const restarted = await app.launch(files);
    for (const edit of edits) {
        await edit.reopened();
    }
    await app.settings(nightly);
    await checkSettings(nightly);
    await app.keys('close', 'quit');
    await app.stopped(restarted);
    console.log('Verified', route.name, 'PIDs', old.pid, nextPid, restarted.pid);
}

assert.equal(process.env.EVB_INSTALLED_UPDATE_CHECK, 'true');
assert.equal(process.env.RUNNER_ENVIRONMENT, 'github-hosted');
const args = process.argv.slice(2);
const original = await plan(args);
const { target, routes, destination } = original;
const completed: string[] = [];
assert.equal(target.platform, process.platform);
assert.equal(target.arch, process.arch);
assert.ok(!existsSync(destination), 'Refusing a stale receipt');
const scratch = await mkdtemp(join(v.parse(v.string(), process.env.RUNNER_TEMP), 'installed-update-'));
const app = await reader(scratch);
for (const route of routes) {
    const directory = await mkdtemp(join(scratch, route.name + '-'));
    if (route.automatic) {
        if (route.nightly) {
            await retireMac(scratch);
        }
        await freshAccount();
        await install(route.from, directory);
        await mkdir(profile, { recursive: true });
        await writeFile(preferences, JSON.stringify({ ...DEFAULT_SETTINGS, ...choices, updateChannel: 'stable' }), { flag: 'wx' });
    }
    await verifyInstalled(route.from, directory);
    try {
        await exercise(app, route, directory);
        completed.push(route.name);
    } catch (error) {
        if (route.automatic) {
            await diagnose(route);
        }
        throw error;
    }
}
await finish(args, original, completed);
