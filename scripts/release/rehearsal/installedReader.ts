import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, realpath, rename } from 'node:fs/promises';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import * as v from 'valibot';
import type { INativeTarget } from '../nativeArtifacts';
import { requireSigningRunner } from './hostedRunner';
import { fingerprint } from './installedProfile';

const exec = promisify(execFile);
const linuxKeys = {
    end: 'End',
    space: 'space',
    '2': '2',
    '3': '3',
    '4': '4',
    note: 'ctrl+shift+n',
    place: 'pointer',
    commit: 'ctrl+Return',
    save: 'ctrl+s',
    close: 'ctrl+w',
    quit: 'ctrl+q',
    up: 'Up',
    down: 'Down',
    enter: 'Return',
    escape: 'Escape',
    settings: 'ctrl+comma',
} as const satisfies Readonly<Record<string, string>>;
type TKey = keyof typeof linuxKeys;
const appName = 'EVB Viewer';
const os = { win32: 'Windows', darwin: 'macOS', linux: 'Linux' } as const;

async function output(file: string, args: string[], windowsVerbatimArguments = false) {
    const result = await exec(file, args, { timeout: 180_000, windowsHide: true, windowsVerbatimArguments });
    return result.stdout.trim();
}

/** Electron's quitAndInstall(false, true) starts an assisted installer. The
 * native launcher handles its own silent update, without this driver. */
export async function finishElectronWizard(executable: string, version: string, sha256: string) {
    assert.equal(process.platform, 'win32');
    const child = spawn(
        'pwsh.exe',
        ['-NoProfile', '-NonInteractive', '-File', resolve('scripts/release/rehearsal/installedWizard.ps1'), executable, version, sha256],
        { stdio: 'inherit', windowsHide: true, timeout: 210_000 },
    );
    assert.deepEqual(await once(child, 'close'), [0, null], 'Assisted update did not finish');
}

// The installed app and RUNNER_TEMP can be on different drives. Keep a failed
// binary outside the install tree, on its original volume, until repair ends.
export async function displaceExecutable(executable: string) {
    const folder = await mkdtemp(join(dirname(dirname(executable)), 'failed-reader-'));
    const displaced = join(folder, 'failed.exe');
    await rename(executable, displaced);
    return displaced;
}

export async function waitUntil(description: string, check: () => Promise<boolean>, timeout = 60_000) {
    const deadline = Date.now() + timeout;
    do {
        if (await check()) {
            return;
        }
        await delay(300);
    } while (Date.now() < deadline);
    throw new Error('Timed out waiting for ' + description);
}

function paths(platform: INativeTarget['platform']) {
    const home = homedir();
    if (platform === 'darwin') {
        const root = join(home, 'Applications', appName + '.app');
        return {
            root,
            executable: join(root, 'Contents/MacOS', appName),
            asar: join(root, 'Contents/Resources/app.asar'),
            profile: join(home, 'Library/Application Support', appName),
            stage: join(home, 'Library/Caches/com.evb.viewer.update'),
        };
    }
    if (platform === 'win32') {
        const local = v.parse(v.pipe(v.string(), v.nonEmpty()), process.env.LOCALAPPDATA);
        // NSIS must remember the user's actual path on both updater legs.
        const root = join(local, 'Custom Location', appName);
        return {
            root,
            executable: join(root, appName + '.exe'),
            asar: join(root, 'resources/app.asar'),
            profile: join(v.parse(v.pipe(v.string(), v.nonEmpty()), process.env.APPDATA), appName),
            stage: join(local, 'evb-viewer-updater'),
        };
    }
    const root = join('/opt', appName);
    return {
        root,
        executable: join(root, 'evb-viewer'),
        asar: join(root, 'resources/app.asar'),
        profile: join(process.env.XDG_CONFIG_HOME || join(home, '.config'), appName),
        stage: null,
    };
}

/** Own a clean, one-use hosted account. Never install over a previous
 * version or profile outside the sequence started by this instance. */
export async function installedReader(directory: string, { platform }: INativeTarget) {
    requireSigningRunner(process.env, os[platform], 'rehearsal');
    assert.equal(process.platform, platform);
    const { root, executable, asar, profile, stage } = paths(platform);
    const shipItLog = platform === 'darwin' ? join(homedir(), 'Library/Caches/com.evb.viewer.ShipIt/ShipIt_stderr.log') : null;
    for (const path of [root, profile, stage, shipItLog].filter((entry) => entry !== null)) {
        assert.ok(!existsSync(path), 'Rehearsal needs a fresh account and an empty installation');
    }
    assert.equal(process.env.EVB_APP_STATE_DIR, undefined);
    assert.equal(process.env.EVB_AUTOMATION_USER_DATA_DIR, undefined);
    async function windowsRegistration(version: string) {
        await output('powershell.exe', [
            '-NoProfile',
            '-NonInteractive',
            '-ExecutionPolicy',
            'Bypass',
            '-File',
            resolve('scripts/release/rehearsal/installedRegistration.ps1'),
            executable,
            version,
        ]);
        console.log('Verified Windows registrations', version);
    }
    if (platform === 'win32') {
        await windowsRegistration('absent');
    }
    const input = join(directory, 'reader-input');
    if (platform === 'darwin') {
        await output('swiftc', ['scripts/release/rehearsal/installedWindow.swift', '-o', input]);
        await mkdir(dirname(root), { recursive: true });
    }
    let linuxPid: number | undefined;
    async function keys(...names: TKey[]) {
        if (platform === 'linux') {
            assert.ok(linuxPid);
            if (!names.length) {
                return linuxPid;
            }
            const windows = await output('xdotool', ['search', '--onlyvisible', '--name', '.']);
            const ids = windows.split(/\s+/u).filter(Boolean);
            assert.equal(ids.length, 1, 'Expected one reader window on the isolated X server');
            const id = v.parse(v.pipe(v.string(), v.regex(/^\d+$/u)), ids[0]);
            const args = ['windowfocus', '--sync', id];
            for (const name of names) {
                if (name === 'place') {
                    const geometry = await output('xdotool', ['getwindowgeometry', '--shell', id]);
                    const width = Number(geometry.match(/^WIDTH=(\d+)$/mu)?.[1]);
                    const height = Number(geometry.match(/^HEIGHT=(\d+)$/mu)?.[1]);
                    assert.ok(width > 400 && height > 300);
                    args.push(
                        'mousemove',
                        '--window',
                        id,
                        String(Math.round(width / 2)),
                        String(Math.round(height * 0.6)),
                        'click',
                        '1',
                        'sleep',
                        '0.3',
                    );
                } else {
                    args.push('key', linuxKeys[name], 'sleep', '0.15');
                }
            }
            await output('xdotool', args);
            return;
        }
        const value =
            platform === 'darwin'
                ? await output(input, [executable, ...names])
                : await output('powershell.exe', [
                      '-NoProfile',
                      '-NonInteractive',
                      '-ExecutionPolicy',
                      'Bypass',
                      '-File',
                      resolve('scripts/release/rehearsal/installedWindow.ps1'),
                      executable,
                      ...names,
                  ]);
        const pid = v.parse(v.pipe(v.string(), v.regex(/^\d+$/u), v.transform(Number)), value);
        if (names.length) {
            assert.ok(pid > 0, 'The installed reader exited before input');
        }
        return pid;
    }

    async function install(installer: string, sha256: string, version: string) {
        assert.equal(await fingerprint(installer), sha256, 'Installer changed after admission');
        if (platform === 'linux') {
            const expected = version.replace('-nightly.', '~nightly.');
            assert.equal(await output('dpkg-deb', ['-f', installer, 'Package']), 'evb-viewer');
            assert.equal(await output('dpkg-deb', ['-f', installer, 'Version']), expected);
            await output('sudo', ['-n', 'dpkg', '--install', installer]);
            assert.equal(await output('dpkg-query', ['-W', '-f=$' + '{Version}', 'evb-viewer']), expected);
        } else if (platform === 'win32') {
            // The /D= argument must be last and unquoted, even with spaces.
            await output(installer, ['/S', '/currentuser', '/D=' + root], true);
        } else {
            const mount = join(directory, 'disk-' + version);
            await output('xcrun', ['stapler', 'validate', installer]);
            await output('spctl', ['--assess', '--type', 'open', '--context', 'context:primary-signature', installer]);
            await output('hdiutil', ['attach', '-readonly', '-nobrowse', '-noautoopen', '-mountpoint', mount, installer]);
            try {
                const bundle = join(mount, appName + '.app');
                await verifyMac(bundle);
                assert.ok(!existsSync(root));
                await output('ditto', [bundle, root]);
                await verifyMac(root);
            } finally {
                await output('hdiutil', ['detach', mount]);
            }
        }
        assert.ok(existsSync(executable), 'Missing executable in the original installation directory');
        console.log('Installed package', version);
    }

    async function verifyMac(bundle: string) {
        const team = v.parse(v.pipe(v.string(), v.regex(/^[A-Z0-9]{10}$/u)), process.env.EVB_MACOS_DEVELOPER_TEAM_ID);
        await output('codesign', [
            '--verify',
            '--strict',
            '--deep',
            // Without the leading "=" codesign interprets the rule as a filename.
            '-R=anchor apple generic and identifier "com.evb.viewer" and certificate leaf[subject.OU] = "' + team + '"',
            bundle,
        ]);
        await output('spctl', ['--assess', '--type', 'execute', bundle]);
    }

    function start(source?: string) {
        const child = spawn(executable, source ? [source] : [], { stdio: 'ignore' });
        child.on('error', (error) => console.error('Reader launch failed', error.message));
        if (platform === 'linux') {
            linuxPid = child.pid;
            child.once('exit', () => {
                if (linuxPid === child.pid) {
                    linuxPid = undefined;
                }
            });
        }
        child.unref();
    }

    async function openFile(source: string) {
        assert.equal(platform, 'darwin');
        await output('/usr/bin/open', ['-a', root, source]);
    }

    // No manual start here. The outgoing ShipIt must run the incoming
    // launch-only helper at its old path after replacing the Electron app.
    async function expectShipItLaunch(version: string) {
        assert.ok(shipItLog);
        await waitUntil(
            'ShipIt to replace the installed Electron bundle',
            async () => !existsSync(asar) && existsSync(executable),
            150_000,
        );
        const plist = join(root, 'Contents/Info.plist');
        assert.equal(await output('/usr/bin/plutil', ['-extract', 'CFBundleShortVersionString', 'raw', '-o', '-', plist]), version);
        console.log('ShipIt replaced Electron with', version);
        await waitUntil('ShipIt to invoke the installed launcher', async () =>
            (await readFile(shipItLog, 'utf8')).includes('EVB Viewer ShipIt ___launch___'),
        );
        console.log('ShipIt invoked ___launch___ in', version);
    }

    async function stopped() {
        await waitUntil('installed reader exit', async () => (platform === 'linux' ? linuxPid === undefined : (await keys()) === 0));
    }

    async function interrupt() {
        const pid = await keys();
        assert.ok(pid && pid > 1, 'No installed reader to interrupt');
        process.kill(pid, 'SIGKILL');
        await stopped();
    }

    async function verifyNative(version: string) {
        assert.equal(existsSync(asar), false, 'Electron payload survived replacement');
        assert.equal(await output(executable, ['--version']), version);
        if (platform === 'darwin') {
            await verifyMac(root);
        } else if (platform === 'win32') {
            await windowsRegistration(version);
        } else {
            assert.equal(await realpath('/usr/bin/evb-viewer'), executable);
            const desktop = await readFile('/usr/share/applications/evb-viewer.desktop', 'utf8');
            assert.ok(desktop.split('\n').includes('Exec="' + executable + '" %U'));
            const types = desktop.match(/^MimeType=(.*)$/mu)?.[1]?.split(';');
            for (const mime of ['application/pdf', 'image/vnd.djvu', 'image/jp2']) {
                assert.ok(types?.includes(mime), 'Missing desktop association ' + mime);
            }
        }
    }

    async function uninstall() {
        await stopped();
        if (platform === 'win32') {
            await output(join(root, 'Uninstall EVB Viewer.exe'), ['/currentuser', '/S']);
            await waitUntil('NSIS uninstall', async () => !existsSync(executable) && !existsSync(join(root, 'Uninstall EVB Viewer.exe')));
            await windowsRegistration('absent');
        } else if (platform === 'linux') {
            await output('sudo', ['-n', 'dpkg', '--remove', 'evb-viewer']);
            assert.ok(!existsSync('/usr/share/applications/evb-viewer.desktop'));
            assert.ok(!existsSync('/usr/bin/evb-viewer'));
        } else {
            // A drag installation has no uninstaller. Keep the displaced bundle
            // in the disposable job directory until the whole drill is over.
            await rename(root, join(directory, 'removed.app'));
        }
        assert.ok(!existsSync(executable));
        console.log('Removed the installed application');
    }

    async function stageIdle() {
        assert.ok(stage);
        const lock = join(stage, '.lock');
        if (!existsSync(lock)) {
            return false;
        }
        // A signed package may take several seconds to verify after the
        // download. Probe the selector's advisory lock, without changing it.
        if (platform === 'darwin') {
            return (await output(input, [executable, 'stage-idle', lock])) === 'idle';
        }
        return (
            (await output('powershell.exe', [
                '-NoProfile',
                '-NonInteractive',
                '-Command',
                String.raw`$lock = Join-Path $env:LOCALAPPDATA 'evb-viewer-updater\.lock'
                try { [IO.File]::Open($lock, 'Open', 'Read', 'None').Dispose(); 'idle' } catch [IO.IOException] { 'busy' }`,
            ])) === 'idle'
        );
    }

    async function disable() {
        await stopped();
        // Retain the entire failed Mac bundle until the higher version works.
        if (platform === 'darwin') {
            const damaged = join(directory, 'failed.app');
            await rename(root, damaged);
            await rename(join(damaged, 'Contents/MacOS', appName), join(directory, 'failed-binary'));
        } else if (platform === 'win32') {
            await displaceExecutable(executable);
        } else {
            await output('sudo', ['-n', 'mv', executable, join(directory, 'failed-binary')]);
        }
        assert.ok(!existsSync(executable));
        console.log('Disabled the previous executable, retaining its user profile');
    }
    return {
        profile,
        executable,
        asar,
        stage,
        start,
        openFile,
        expectShipItLaunch,
        stopped,
        interrupt,
        install,
        verifyNative,
        uninstall,
        disable,
        keys,
        stageIdle,
    };
}

export type TInstalledReader = Awaited<ReturnType<typeof installedReader>>;
