import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';
import { lstat, mkdir, mkdtemp, readdir, readlink, rename } from 'node:fs/promises';
import { homedir } from 'node:os';
import { dirname, join, relative } from 'node:path';
import { promisify } from 'node:util';
import * as v from 'valibot';
import { fingerprint } from '../installedProfile';
import type { TPackage } from './plan';

export const mac = process.platform === 'darwin';
export const windows = process.platform === 'win32';
const exec = promisify(execFile);
export async function output(file: string, args: string[], windowsVerbatimArguments = false) {
    return (await exec(file, args, { windowsVerbatimArguments, windowsHide: true, timeout: 180_000 })).stdout.trim();
}
const required = v.pipe(v.string(), v.nonEmpty());
const support = join(homedir(), 'Library/Application Support');
const local = windows ? v.parse(required, process.env.LOCALAPPDATA) : '';
const config = mac ? support : windows ? v.parse(required, process.env.APPDATA) : process.env.XDG_CONFIG_HOME || join(homedir(), '.config');
const data = mac ? support : windows ? local : process.env.XDG_STATE_HOME || join(homedir(), '.local/state');
export const profile = join(config, 'EVB Viewer');
export const states = join(data, 'evb-viewer-state');
export const stage = mac
    ? join(homedir(), 'Library/Caches/com.evb.viewer.update')
    : join(windows ? local : process.env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'evb-viewer-native-updater');
const app = mac ? '/Applications/EVB Viewer.app' : windows ? join(local, 'Programs', 'EVB Viewer') : '/opt/EVB Viewer';
export const executable = join(app, mac ? 'Contents/MacOS/EVB Viewer' : windows ? 'EVB Viewer.exe' : 'evb-viewer');
export const controls = join(import.meta.dirname, '..');
export const ps = ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File'];
async function registration(version: string) {
    await output('powershell.exe', [...ps, join(import.meta.dirname, 'registration.ps1'), app, version]);
}

export async function freshAccount() {
    for (const path of [profile, states, stage, app]) {
        assert.ok(!existsSync(path), 'Requires a fresh hosted account and an empty installation');
    }
    if (windows) {
        await registration('absent');
    }
}

// Each Mac opt-in starts from a fresh installation. Preserve the previous
// route's files separately, only after verified quit.
export async function retireMac(directory: string) {
    assert.ok(mac);
    const dest = await mkdtemp(join(directory, 'finished-'));
    for (const [i, path] of [profile, states, stage, app].entries()) {
        if (existsSync(path)) {
            await rename(path, join(dest, String(i)));
        }
    }
}

async function signCheck(bundle: string) {
    const team = v.parse(v.pipe(v.string(), v.regex(/^[A-Z0-9]{10}$/u)), process.env.EVB_MACOS_DEVELOPER_TEAM_ID);
    await output('codesign', [
        '--verify',
        '--strict',
        '--deep',
        '-R=anchor apple generic and identifier "com.evb.viewer" and certificate leaf[subject.OU] = "' + team + '"',
        bundle,
    ]);
    await output('spctl', ['--assess', '--type', 'execute', bundle]);
    await output('xcrun', ['stapler', 'validate', bundle]);
}

async function compareFiles(source: string, dest: string) {
    let files = 0;
    for (const entry of await readdir(source, { recursive: true, withFileTypes: true })) {
        const path = join(entry.parentPath, entry.name);
        const installed = join(dest, relative(source, path));
        if (entry.isSymbolicLink()) {
            assert.equal(await readlink(installed), await readlink(path));
        } else if (entry.isFile()) {
            assert.ok((await lstat(installed)).isFile());
            assert.equal(await fingerprint(installed), await fingerprint(path), entry.name + ' differs from package');
            files++;
        }
    }
    if (mac || windows) {
        assert.deepEqual((await readdir(dest, { recursive: true })).sort(), (await readdir(source, { recursive: true })).sort());
    }
    assert.ok(files >= 3, 'Missing packaged program or helpers');
    console.log('Verified installed files', files);
}

export async function install(pkg: TPackage, directory: string) {
    const { file, version } = pkg;
    assert.equal(await fingerprint(file), pkg.proof.sha256);
    if (mac) {
        const mount = await mkdtemp(join(directory, 'disk-'));
        await output('xcrun', ['stapler', 'validate', file]);
        await output('hdiutil', ['attach', '-readonly', '-nobrowse', '-noautoopen', '-mountpoint', mount, file]);
        try {
            const bundle = join(mount, 'EVB Viewer.app');
            await signCheck(bundle);
            if (existsSync(app)) {
                await rename(app, join(await mkdtemp(join(directory, 'before-')), 'viewer.app'));
            }
            await output('ditto', [bundle, app]);
        } finally {
            await output('hdiutil', ['detach', mount]);
        }
    } else if (windows) {
        // NSIS takes the unquoted destination, including spaces, as its last argument.
        await output(file, ['--updated', '/S', '/currentuser', '/D=' + app], true);
    } else {
        assert.equal(await output('dpkg-deb', ['-f', file, 'Package']), 'evb-viewer');
        assert.equal(await output('dpkg-deb', ['-f', file, 'Version']), version);
        assert.equal(await output('dpkg-deb', ['-f', file, 'Architecture']), await output('dpkg', ['--print-architecture']));
        await output('sudo', ['-n', 'apt-get', 'install', '-y', file]);
    }
}

export async function verifyInstalled(pkg: TPackage, directory: string) {
    const unpack = await mkdtemp(join(directory, 'payload-'));
    const { file, version } = pkg;
    assert.equal(await fingerprint(file), pkg.proof.sha256);
    if (mac) {
        await signCheck(app);
        const zip = join(dirname(file), pkg.payload.name);
        assert.equal(await fingerprint(zip), pkg.payload.sha256);
        await output('ditto', ['-x', '-k', zip, unpack]);
        await compareFiles(join(unpack, 'EVB Viewer.app'), app);
    } else if (windows) {
        await registration(version);
        const outer = join(unpack, 'setup');
        const payload = join(unpack, 'files');
        await mkdir(outer);
        await output('7z', ['x', '-y', '-o' + outer, file, '$PLUGINSDIR/app-*.7z', '$TEMP/*/Uninstall EVB Viewer.exe']);
        const plugins = join(outer, '$PLUGINSDIR');
        const archives = (await readdir(plugins)).filter((name) => /^app-.+\.7z$/u.test(name));
        assert.equal(archives.length, 1);
        await output('7z', ['x', '-y', '-o' + payload, join(plugins, v.parse(required, archives[0]))]);
        const uninstall = 'Uninstall EVB Viewer.exe';
        const found = (await readdir(outer, { recursive: true })).filter((name) => name.endsWith(uninstall));
        assert.equal(found.length, 1);
        await rename(join(outer, v.parse(required, found[0])), join(payload, uninstall));
        await compareFiles(payload, app);
    } else {
        assert.equal(await output('dpkg-query', ['-W', '-f=${Version}', 'evb-viewer']), version);
        assert.equal(await output('sudo', ['-n', 'dpkg', '--audit']), '');
        assert.equal(await output('sudo', ['-n', 'dpkg', '-V', 'evb-viewer']), '');
        await output('dpkg-deb', ['-x', file, unpack]);
        await compareFiles(unpack, '/');
    }
    v.parse(
        v.object({
            version: v.literal(version),
            distribution: v.literal('stable'),
            release: v.literal(true),
            rehearsal: v.literal(false),
            arch: v.literal(process.arch === 'arm64' ? 'aarch64' : 'x86_64'),
            fixture: v.literal(false),
            debug: v.literal(false),
        }),
        JSON.parse(await output(executable, ['--build-info'])),
    );
}
