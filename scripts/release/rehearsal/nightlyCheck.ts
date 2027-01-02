/** Start the signed Mac Nightly on a disposable hosted runner, open a PDF,
 * save a note and read it back without the app. */
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, readdir, realpath, writeFile } from 'node:fs/promises';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { promisify } from 'node:util';
import { PDFDocument } from 'pdf-lib';
import * as v from 'valibot';
import { nativeInstallerNames, nativeTargets } from '../nativeArtifacts';
import { waitForComposition } from './installedProfile';
import { saveAndQuit } from './installedProof';
import { waitUntil } from './installedReader';

const exec = promisify(execFile);
const environment = v.object({
    RUNNER_ENVIRONMENT: v.literal('github-hosted'),
    RUNNER_OS: v.literal('macOS'),
    EVB_NIGHTLY_CHECK: v.literal('true'),
    EVB_RELEASE_VERSION: v.pipe(v.string(), v.nonEmpty()),
    EVB_MACOS_DEVELOPER_TEAM_ID: v.pipe(v.string(), v.regex(/^[A-Z0-9]{10}$/u)),
});

async function output(file: string, args: string[]) {
    return (await exec(file, args, { timeout: 180_000 })).stdout.trim();
}

const { EVB_RELEASE_VERSION: version, EVB_MACOS_DEVELOPER_TEAM_ID: team } = v.parse(environment, process.env);
const support = join(homedir(), 'Library/Application Support');
const profile = join(support, 'EVB Viewer');
// EVB Viewer keeps its drafts here, in one folder per profile. Next keeps them in its profile.
const states = join(support, 'evb-viewer-state');
const app = '/Applications/EVB Viewer.app';
assert.ok(!existsSync(profile) && !existsSync(states) && !existsSync(app), 'The check needs a fresh account without EVB Viewer');

const packages = v.parse(v.pipe(v.string(), v.nonEmpty()), process.argv[2]);
const directory = await mkdtemp(join(tmpdir(), 'nightly-check-'));
const { primary } = nativeInstallerNames(nativeTargets('mac')['mac-arm64'], version, 'native-nightly');
const installer = join(resolve(packages), primary);
const mount = join(directory, 'disk');
await output('xcrun', ['stapler', 'validate', installer]);
await output('hdiutil', ['attach', '-readonly', '-nobrowse', '-noautoopen', '-mountpoint', mount, installer]);
try {
    await output('ditto', [join(mount, 'EVB Viewer.app'), app]);
} finally {
    await output('hdiutil', ['detach', mount]);
}
await output('codesign', [
    '--verify',
    '--strict',
    '--deep',
    `-R=anchor apple generic and identifier "com.evb.viewer" and certificate leaf[subject.OU] = "${team}"`,
    app,
]);
await output('spctl', ['--assess', '--type', 'execute', app]);
const executable = join(app, 'Contents/MacOS/EVB Viewer');
assert.equal(await output(executable, ['--version']), version);

const input = join(directory, 'reader-input');
await output('swiftc', ['scripts/release/rehearsal/installedWindow.swift', '-o', input]);
const reader = {
    async keys(...names: string[]) {
        const pid = Number(await output(input, [executable, ...names]));
        assert.ok(Number.isSafeInteger(pid));
        assert.ok(names.length === 0 || pid > 0, 'EVB Viewer exited before input');
        return pid;
    },
    async stopped() {
        await waitUntil('EVB Viewer to quit', async () => (await reader.keys()) === 0);
    },
};

const pdf = await PDFDocument.create();
pdf.addPage([612, 792]).drawText('Nightly check', { x: 40, y: 730, size: 16 });
const created = join(directory, 'nightly check.pdf');
await writeFile(created, await pdf.save(), { flag: 'wx' });
const source = await realpath(created);

const child = spawn(executable, [source], { stdio: 'ignore' });
child.on('error', (error) => console.error('EVB Viewer did not start:', error.message));
child.unref();
try {
    await waitUntil('EVB Viewer to start', async () => (await reader.keys()) > 0);
    await waitUntil('the PDF among the recent files', async () => existsSync(join(profile, 'recentFiles.json')));
    await reader.keys('note', 'place', '2');
    const [state, ...others] = await readdir(states);
    assert.ok(state && others.length === 0, 'Expected the drafts of one profile');
    const drafts = join(states, state);
    const note = await waitForComposition(drafts, source, '2');
    await saveAndQuit({ ...reader, profile: drafts }, source, [{ annotation: note.annotation, kind: note.kind, text: '2' }]);
    console.log('EVB Viewer', version, 'started, opened a PDF and saved a note');
} catch (error) {
    await output('screencapture', ['-x', join(resolve(packages), 'failure.png')]).catch(() => {});
    throw error;
}
