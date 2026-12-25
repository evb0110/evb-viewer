import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { loadImage } from '@napi-rs/canvas';
import { parse } from 'yaml';
import { parseMacUpdaterFileEntries } from '../../scripts/release/notarize-macos-dmgs.mjs';
import { macBundleInfo, macDmgOptions, selectDeveloperId, stageLegacyLauncher } from './package-macos.mjs';
import { nativeInstallerNames } from '../../scripts/release/nativeArtifacts.ts';
import { requireSigningRunner } from '../../scripts/release/rehearsal/hostedRunner.ts';
import { polkitPolicy } from './deb/polkit-policy.mjs';
import { preinst } from './deb/preinst.mjs';
import { linuxFloor, linuxMimeTypes, packagePlan, reserveOutput, updateMetadata, verifyBuild } from './package-plan.mjs';
import { nativeSystemDllPattern, windowsSigning } from './package-windows.mjs';
import { findRejectedWindowsDlls } from './windows-dll-policy.mjs';

const shipping = parse(readFileSync(new URL('../../electron-builder.yml', import.meta.url), 'utf8'));
const version = '0.0.1-nightly.20261220.2';
const team = 'ABCDE12345';
const env = {
    GITHUB_WORKFLOW_REF: 'evb0110/evb-viewer/.github/workflows/release.yml@refs/heads/main',
    GITHUB_EVENT_NAME: 'workflow_dispatch',
    GITHUB_REF: 'refs/heads/main',
    GITHUB_REF_PROTECTED: 'true',
    GITHUB_SHA: '3'.repeat(40),
    EVB_RELEASE_TARGET_SHA: '3'.repeat(40),
    EVB_RELEASE_DRY_RUN: 'true',
    RUNNER_ENVIRONMENT: 'github-hosted',
    RUNNER_OS: 'macOS',
    EVB_RELEASE_CHANNEL: 'nightly',
    EVB_NATIVE_DRILL: 'true',
    EVB_RELEASE_DESKTOP: 'rehearsal',
    EVB_MACOS_DEVELOPER_TEAM_ID: team,
};
const targets = [
    ['darwin', 'arm64'],
    ['linux', 'x64'],
    ['linux', 'arm64'],
    ['win32', 'x64'],
    ['win32', 'arm64'],
];
const rehearsal = (platform, arch, extra = {}) => packagePlan({ identity: 'rehearsal', platform, arch, version, env, ...extra });
const scratch = (t) => {
    const dir = mkdtempSync(path.join(tmpdir(), 'native-package-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    return dir;
};

test('Next stays isolated by default for all five targets', () => {
    for (const [platform, arch] of targets) {
        const next = packagePlan({ platform, arch, developmentVersion: '0.1.0', env });
        assert.equal(next.appId, 'com.evb.viewer.next');
        assert.equal(next.executable, 'evb-viewer-next');
        assert.equal(next.helper, undefined);
        assert.equal(next.legacyLauncher, undefined);
        assert.equal(next.expected.release, false);
        assert.equal(next.expected.macTeam, null);
        assert.equal(next.expected.windowsPublisher, null);
        assert.equal(updateMetadata(next, ''), undefined);
    }
});

test('Next releases keep a separate install, updater and profile on every target', () => {
    for (const [platform, arch] of targets) {
        const plan = rehearsal(platform, arch);
        assert.notEqual(plan.appId, shipping.appId);
        assert.equal(plan.appId, 'com.evb.viewer.next');
        assert.equal(plan.legacyLauncher, undefined);
        assert.equal(plan.productName, 'EVB Viewer Next');
        assert.equal(plan.executable, 'evb-viewer-next');
        assert.equal(plan.packageName, 'evb-viewer-next');
        assert.equal(plan.prefix, 'EVB-Viewer-Next');
        assert.equal(plan.expected.distribution, 'direct');
        assert.equal(plan.expected.rehearsal, true);
        assert.equal(plan.helper, platform === 'win32' ? 'evb-update-launcher' : 'evb-update-helper');
        assert.equal(plan.files[0][1], plan.executable + plan.extension);
    }
    const info = macBundleInfo(rehearsal('darwin', 'arm64'), shipping);
    assert.equal(info.CFBundleShortVersionString, version);
    assert.equal(info.CFBundleVersion, version);
    assert.equal(info.CFBundleExecutable, 'evb-viewer-next');
    assert.equal(info.LSMinimumSystemVersion, '14.0');
    assert.equal(info.LSUIElement, undefined);
});

test('Next can open every Stable file type and never claims to be its default', () => {
    const extensions = shipping.fileAssociations.map(({ ext }) => ext);
    const info = macBundleInfo(rehearsal('darwin', 'arm64'), shipping);
    assert.deepEqual(
        info.CFBundleDocumentTypes.flatMap((type) => type.CFBundleTypeExtensions),
        extensions,
    );
    assert.ok(info.CFBundleDocumentTypes.every((type) => type.LSHandlerRank === 'Alternate'));
    assert.equal(info.UTImportedTypeDeclarations[0].UTTypeIdentifier, 'com.lizardtech.djvu');
    assert.deepEqual(linuxMimeTypes(shipping), ['application/pdf', 'image/vnd.djvu', 'image/jp2', 'image/vnd.djvu+multipage']);
    const installer = readFileSync(new URL('../../build/installer.nsh', import.meta.url), 'utf8');
    assert.deepEqual(
        [...installer.matchAll(/^ {2}!insertmacro evbNextType \$\{ACTION\} (\w+) /gmu)].map(([, ext]) => ext),
        extensions,
    );
    assert.doesNotMatch(installer, /WriteRegStr HKCU "Software\\Classes\\\.\$\{EXT\}"/u);
});

test('Next uses the Stable Finder layout with its own artwork at both display scales', async () => {
    const artwork = fileURLToPath(new URL('../assets/next/', import.meta.url));
    const dmg = macDmgOptions(shipping, artwork);
    assert.deepEqual(dmg.contents, shipping.dmg.contents);
    assert.equal(dmg.iconSize, shipping.dmg.iconSize);
    assert.equal(dmg.writeUpdateInfo, false);
    assert.equal(dmg.background, path.join(artwork, 'dmg-background.png'));
    for (const scale of [1, 2]) {
        const image = await loadImage(scale === 1 ? dmg.background : dmg.background.replace(/\.png$/u, '@2x.png'));
        assert.deepEqual([image.width, image.height], [600 * scale, 450 * scale]);
    }
});

test('both Electron ShipIt resource paths resolve to one launch helper', { skip: process.platform === 'win32' }, (t) => {
    const dir = scratch(t);
    const app = path.join(dir, 'EVB Viewer.app');
    const source = path.join(dir, 'evb-shipit');
    writeFileSync(source, 'launcher', { mode: 0o755 });
    const require = createRequire(import.meta.url);
    const builder = createRequire(createRequire(require.resolve('electron-builder')).resolve('app-builder-lib'));
    stageLegacyLauncher(app, source, version, builder('plist'));
    const framework = path.join(app, 'Contents/Frameworks/Squirrel.framework');
    const executable = realpathSync(path.join(framework, 'Versions/A/Squirrel'));
    for (const prefix of ['', 'Versions/A']) {
        const resource = path.join(framework, prefix, 'Resources/ShipIt');
        assert.equal(realpathSync(resource), executable);
        assert.equal(readFileSync(resource, 'utf8'), 'launcher');
    }
});

test('rehearsal, Store validation and Nightly versions cannot cross lanes', () => {
    const win = (patch) => rehearsal('win32', 'x64', patch);
    const real = { identity: 'nightly', version: '0.1.631-nightly.20261220.1' };
    assert.throws(() => win({ version: real.version }));
    assert.throws(() => win({ version: '0.0.1-nightly.20260231.1' }));
    assert.throws(() => win({ identity: 'next', developmentVersion: '0.1.0' }));
    assert.throws(() => win({ identity: 'nightly' }));
    assert.throws(() => win({ ...real, env: {} }));
    assert.throws(() => win({ ...real, env: { ...env, EVB_NATIVE_DRILL: 'false' } }));
    assert.throws(() => win(real));
    const hosted = {
        ...env,
        RUNNER_OS: 'Windows',
        EVB_RELEASE_VERSION: real.version,
        EVB_RELEASE_DRY_RUN: 'false',
        EVB_NATIVE_DRILL: 'false',
        EVB_RELEASE_DESKTOP: 'native',
    };
    assert.throws(() => win({ ...real, env: { ...env, RUNNER_OS: 'Windows' } }));
    assert.equal(win({ ...real, env: hosted }).expected.rehearsal, false);
    assert.throws(() => requireSigningRunner(hosted, 'Windows', 'rehearsal'));
    for (const patch of [
        { EVB_RELEASE_DESKTOP: 'electron' },
        { EVB_RELEASE_VERSION: version },
        { EVB_RELEASE_DRY_RUN: 'true' },
        { EVB_NATIVE_DRILL: 'true' },
        { EVB_REHEARSAL_ORIGIN: 'https://127.0.0.1' },
        { EVB_REHEARSAL_CA_DER: '/tmp/private' },
        { GITHUB_SHA: '4'.repeat(40) },
        { EVB_RELEASE_CHANNEL: 'stable' },
    ]) {
        assert.throws(() => win({ ...real, env: { ...hosted, ...patch } }));
    }
    assert.throws(() => win({ identity: 'store' }));
    const store = win({ identity: 'store', version: '0.1.631' });
    assert.equal(store.expected.distribution, 'store');
    assert.equal(store.helper, undefined);
    assert.equal(updateMetadata(store, ''), undefined);
    assert.throws(() => rehearsal('darwin', 'x64'));
    assert.throws(() => rehearsal('linux', 'ia32'));
    assert.throws(() => rehearsal('darwin', 'arm64', { env: {} }));
});

test('EVB Viewer takes the names and files an installed Electron version looks for', (t) => {
    const dir = scratch(t);
    const release = '0.1.638';
    const names = [];
    for (const [platform, arch] of targets) {
        const plan = packagePlan({ identity: 'stable', unsigned: true, platform, arch, version: release, env: {} });
        assert.equal(plan.appId, shipping.appId);
        assert.equal(plan.productName, shipping.productName);
        assert.equal(plan.packageName, 'evb-viewer');
        assert.equal(plan.executable, platform === 'linux' ? 'evb-viewer' : 'EVB Viewer');
        assert.equal(plan.expected.distribution, 'stable');
        assert.equal(plan.expected.release, true);
        assert.equal(plan.expected.rehearsal, false);
        assert.equal(plan.expected.macTeam, null);
        assert.equal(plan.legacyLauncher, platform === 'darwin' ? 'evb-shipit' : undefined);
        const { primary, other } = nativeInstallerNames(plan, release);
        for (const name of [primary, ...other].filter((name) => !name.endsWith('.yml'))) {
            writeFileSync(path.join(dir, name), name);
            names.push(name);
        }
        const metadata = updateMetadata(plan, dir);
        if (metadata) {
            names.push(metadata.name);
            const windows = platform === 'win32';
            const feed = parse(metadata.text);
            assert.equal(feed.version, release);
            assert.equal(feed.path, windows ? primary : other[0]);
            // Electron on macOS compares it with the Darwin version, not with 14.0.
            assert.equal(feed.minimumSystemVersion, windows ? '10.0.17134' : undefined);
        }
    }
    // assert-final-release-assets.mjs requires the same nine.
    assert.deepEqual(names.sort(), [
        'EVB-Viewer-0.1.638-amd64.deb',
        'EVB-Viewer-0.1.638-arm64-setup.exe',
        'EVB-Viewer-0.1.638-arm64.deb',
        'EVB-Viewer-0.1.638-arm64.dmg',
        'EVB-Viewer-0.1.638-arm64.zip',
        'EVB-Viewer-0.1.638-x64-setup.exe',
        'latest-mac.yml',
        'latest-win-arm64.yml',
        'latest-win-x64.yml',
    ]);
});

test('EVB Viewer opens the file types of the Electron app under the same names', () => {
    const extensions = shipping.fileAssociations.map(({ ext }) => ext);
    const plan = packagePlan({ identity: 'stable', unsigned: true, platform: 'darwin', arch: 'arm64', version: '0.1.638', env: {} });
    const types = macBundleInfo(plan, shipping).CFBundleDocumentTypes;
    assert.deepEqual(
        types.map(({ CFBundleTypeExtensions: [ext], LSHandlerRank }) => [ext, LSHandlerRank]),
        extensions.map((ext) => [ext, 'Default']),
    );
    // On Windows the builder writes the types from fileAssociations. The setup
    // adds the list in Settings, which must name the same classes.
    for (const [platform, arch] of targets) {
        const { buildsAssociations } = packagePlan({ identity: 'stable', unsigned: true, platform, arch, version: '0.1.638', env: {} });
        assert.equal(buildsAssociations, platform === 'win32');
        assert.equal(rehearsal(platform, arch).buildsAssociations, false);
    }
    const setup = readFileSync(new URL('./windows/stable.nsh', import.meta.url), 'utf8');
    assert.deepEqual(
        [...setup.matchAll(/^ {2}!insertmacro evbCapability (\w+)$/gmu)].map(([, ext]) => ext),
        extensions,
    );
    assert.match(setup, /\$\{if\} \$R0 < 17134/u);
    // The Explorer command keeps the Electron setup's key, so an update replaces it.
    const electron = readFileSync(new URL('../../build/installer.nsh', import.meta.url), 'utf8');
    const key = setup.match(/^!define EVB_COMBINE_KEY "(.+)"$/mu)[1];
    assert.ok(electron.includes(`WriteRegStr HKCU "${key}" ""`));
    assert.match(setup, /\{EVB_COMBINE_KEY\}\\command" "" '"\$INSTDIR\\\$\{APP_EXECUTABLE_FILENAME\}" --combine "%1"'/u);
});

test('a signed EVB Viewer comes only from the protected stable workflow', () => {
    const release = '0.1.638';
    const stable = (patch) => packagePlan({ identity: 'stable', platform: 'win32', arch: 'x64', version: release, env: hosted, ...patch });
    const hosted = {
        ...env,
        RUNNER_OS: 'Windows',
        EVB_RELEASE_CHANNEL: 'stable',
        EVB_RELEASE_DESKTOP: 'native',
        EVB_NATIVE_DRILL: 'false',
        EVB_RELEASE_VERSION: release,
    };
    assert.equal(stable().signed, true);
    // A candidate may be an older commit of main than the workflow.
    const older = '4'.repeat(40);
    assert.equal(requireSigningRunner({ ...hosted, EVB_RELEASE_TARGET_SHA: older }, 'Windows', 'stable', release), older);
    assert.equal(stable({ env: { ...hosted, EVB_RELEASE_DRY_RUN: 'false' } }).signed, true);
    for (const patch of [
        { EVB_RELEASE_CHANNEL: 'nightly' },
        { EVB_RELEASE_DESKTOP: 'electron' },
        { EVB_NATIVE_DRILL: 'true' },
        { EVB_RELEASE_VERSION: '0.1.639' },
        { EVB_RELEASE_TARGET_SHA: 'main' },
        { GITHUB_REF: 'refs/heads/topic' },
        { EVB_REHEARSAL_ORIGIN: 'https://127.0.0.1' },
    ]) {
        assert.throws(() => stable({ env: { ...hosted, ...patch } }));
    }
    assert.throws(() => stable({ version }));
    assert.throws(() => stable({ version, unsigned: true }));
    assert.throws(() => requireSigningRunner(hosted, 'Windows', 'nightly', '0.1.638-nightly.20261225.1'));
    assert.throws(() => rehearsal('win32', 'x64', { unsigned: true }));
});

test('a private feed drill never shares a version or a build with a release', () => {
    const stable = (patch) => packagePlan({ identity: 'stable', platform: 'win32', arch: 'x64', env: {}, ...patch });
    const drill = { version: '0.1.60001', unsigned: true, drill: true };
    for (const [platform, arch] of targets) {
        const plan = stable({ ...drill, platform, arch });
        assert.equal(plan.expected.rehearsal, true);
        assert.equal(plan.expected.distribution, 'stable');
        // A drill binary does not fit into a release package, nor the reverse.
        const release = stable({ version: '0.1.638', unsigned: true, platform, arch });
        const info = { ...release.expected, version: plan.version, binary: 'evb-viewer-next', fixture: false, debug: false };
        assert.throws(() => verifyBuild(plan, 'evb-viewer-next', info), /compiled rehearsal/u);
    }
    for (const patch of [
        { ...drill, drill: false },
        { ...drill, unsigned: false },
        { ...drill, version: '0.1.638' },
        { ...drill, version: '0.1.65536' },
        { ...drill, identity: 'next' },
    ]) {
        assert.throws(() => stable(patch));
    }
    const hosted = {
        ...env,
        RUNNER_OS: 'Windows',
        EVB_RELEASE_CHANNEL: 'stable',
        EVB_RELEASE_DESKTOP: 'native',
        EVB_NATIVE_DRILL: 'false',
        EVB_RELEASE_VERSION: drill.version,
    };
    assert.throws(() => requireSigningRunner(hosted, 'Windows', 'stable', drill.version));
});

test('compiled identity is checked independently for viewer and helper', () => {
    for (const [platform, arch] of targets) {
        const plan = rehearsal(platform, arch);
        for (const binary of ['evb-viewer-next', plan.helper].filter(Boolean)) {
            const info = { ...plan.expected, binary, fixture: false, debug: false };
            assert.deepEqual(verifyBuild(plan, binary, info), info);
            for (const [key, value] of Object.entries(info)) {
                const wrong = typeof value === 'boolean' ? !value : 'other';
                assert.throws(() => verifyBuild(plan, binary, { ...info, [key]: wrong }), key);
            }
            assert.throws(() => verifyBuild(plan, binary, { ...info, unexpected: true }));
            assert.throws(() => verifyBuild(plan, binary, {}));
            // Real identities never allow debug binaries even if allowDebug is passed.
            assert.throws(() => verifyBuild(plan, binary, { ...info, debug: true }, { allowDebug: true }));
        }
    }
    const nextPlan = packagePlan({ identity: 'next', platform: 'linux', arch: 'x64', developmentVersion: '0.1.0', env });
    const debugNextInfo = { ...nextPlan.expected, binary: 'evb-viewer-next', fixture: false, debug: true };
    assert.throws(() => verifyBuild(nextPlan, 'evb-viewer-next', debugNextInfo));
    assert.deepEqual(verifyBuild(nextPlan, 'evb-viewer-next', debugNextInfo, { allowDebug: true }), debugNextInfo);
});

test('staging never replaces an existing directory, file or link', (t) => {
    const root = scratch(t);
    const output = path.join(root, 'nested', 'build');
    reserveOutput(output);
    const keep = path.join(output, 'keep');
    writeFileSync(keep, 'old');
    assert.throws(() => reserveOutput(output));
    assert.throws(() => reserveOutput(keep));
    const link = path.join(root, 'link');
    symlinkSync(output, link, 'junction');
    assert.throws(() => reserveOutput(link));
    assert.equal(readFileSync(keep, 'utf8'), 'old');
});

test('Linux checks the newest glibc import of the entire payload numerically', () => {
    const staticEngine = 'No version information found in this file.';
    const viewer = '  0x0010: Name: GLIBC_2.35  Flags: none  Version: 5';
    assert.equal(linuxFloor(viewer + '\n' + staticEngine, false), '2.35');
    assert.throws(() => linuxFloor(staticEngine, false));
    assert.throws(() => linuxFloor(viewer + '\n  0x0020: Name: GLIBC_2.36  Flags: none  Version: 6', false));
    assert.equal(linuxFloor('GLIBC_2.9 GLIBC_2.2.5 GLIBC_2.35 GLIBC_PRIVATE', false), '2.35');
    assert.equal(linuxFloor('GLIBC_2.2.5', false), '2.2.5');
    assert.equal(linuxFloor('GLIBC_2.43', true), '2.43');
    assert.throws(() => linuxFloor('GLIBC_2.35.1', false));
    assert.throws(() => linuxFloor('GLIBC_2.35 GLIBC_2.36', false));
    assert.throws(() => linuxFloor('GLIBC_PRIVATE', true));
});

test('the Linux password dialog allows one program of the package and nothing without a password', () => {
    for (const [plan, appId, program] of [
        [rehearsal('linux', 'x64'), 'com.evb.viewer.next', '/opt/EVB Viewer Next/evb-update-helper'],
        [
            packagePlan({ identity: 'stable', unsigned: true, platform: 'linux', arch: 'arm64', version: '0.1.638', env: {} }),
            'com.evb.viewer',
            '/opt/EVB Viewer/evb-update-helper',
        ],
    ]) {
        const { path: file, helper, text } = polkitPolicy(plan);
        assert.equal(file, `/usr/share/polkit-1/actions/${appId}.update.policy`);
        assert.equal(helper, program);
        assert.deepEqual(
            [...text.matchAll(/<action id="([^"]+)">/gu)].map(([, id]) => id),
            [`${appId}.update`],
        );
        assert.deepEqual(
            [...text.matchAll(/<allow_\w+>(\w+)</gu)].map(([, answer]) => answer),
            Array(3).fill('auth_admin'),
        );
        assert.deepEqual(
            [...text.matchAll(/<annotate key="[^"]*\.(\w+)">([^<]+)</gu)].map(([, key, value]) => [key, value]),
            [
                ['path', program],
                ['argv1', '--install'],
            ],
        );
        const messages = [...text.matchAll(/<message(?: xml:lang="(\w+)")?>([^<]+)</gu)];
        assert.deepEqual(messages.map(([, language]) => language ?? 'en').sort(), [
            'de',
            'en',
            'es',
            'fr',
            'it',
            'nl',
            'pt',
            'pt_BR',
            'ru',
        ]);
        assert.ok(messages.every(([, , message]) => message.includes(plan.productName) && !message.includes('{')));
    }
});

test(
    'the deb is refused while the Electron app it replaces is open, and never otherwise',
    { skip: process.platform !== 'linux' },
    async (t) => {
        const installRoot = scratch(t);
        const plan = packagePlan({ identity: 'stable', unsigned: true, platform: 'linux', arch: 'x64', version: '0.1.638', env: {} });
        const folder = path.join(installRoot, plan.productName);
        const program = path.join(folder, plan.executable);
        const marker = path.join(folder, 'resources/app.asar');
        mkdirSync(path.dirname(marker), { recursive: true });
        copyFileSync('/bin/sleep', program);
        const run = (...args) => {
            const script = preinst({ ...plan, installRoot });
            const { status, stderr } = spawnSync('/bin/sh', ['-c', script, 'preinst', ...args], { encoding: 'utf8' });
            return [status, stderr];
        };
        const open = async (file) => {
            const app = spawn(file, ['60']);
            t.after(() => app.kill());
            await once(app, 'spawn');
            return app;
        };

        writeFileSync(marker, '');
        await open('/bin/sleep');
        assert.deepEqual(run('upgrade', '0.1.637'), [0, ''], 'closed');
        const app = await open(program);
        const [status, message] = run('upgrade', '0.1.637');
        assert.equal(status, 1);
        assert.match(message, /^EVB Viewer is open\. Save your work, close EVB Viewer, then install this package again\./u);
        assert.equal(app.exitCode, null, 'the open app is left alone');
        assert.deepEqual(run('install'), [0, ''], 'a first install');
        rmSync(marker);
        assert.deepEqual(run('upgrade', '0.1.638'), [0, ''], 'native over native');
    },
);

test('each Next feed describes the actual bytes and one architecture', (t) => {
    const dir = scratch(t);
    const names = new Set();
    for (const [platform, arch] of targets) {
        const plan = rehearsal(platform, arch);
        if (platform === 'linux') {
            assert.equal(updateMetadata(plan, dir), undefined);
            continue;
        }
        const name = 'EVB-Viewer-Next-' + version + '-' + arch + (platform === 'darwin' ? '.zip' : '-setup.exe');
        const file = path.join(dir, name);
        const bytes = Buffer.from(name);
        assert.throws(() => updateMetadata(plan, dir));
        writeFileSync(file, '');
        assert.throws(() => updateMetadata(plan, dir));
        writeFileSync(file, bytes);
        const metadata = updateMetadata(plan, dir);
        names.add(metadata.name);
        const parsed = parse(metadata.text);
        const sha512 = createHash('sha512').update(bytes).digest('base64');
        assert.equal(parsed.version, version);
        assert.equal(parsed.path, name);
        assert.equal(parsed.sha512, sha512);
        assert.deepEqual(parsed.files, [{ url: name, size: bytes.length, sha512 }]);
        if (platform === 'darwin') {
            assert.deepEqual(parseMacUpdaterFileEntries(metadata.name, metadata.text), parsed.files);
        }
    }
    assert.deepEqual(names, new Set(['next-mac.yml', 'next-win-x64.yml', 'next-win-arm64.yml']));
});

test('the Windows 10 system imports cover GPUI and exclude redistributable libraries', () => {
    const pattern = nativeSystemDllPattern();
    for (const name of ['kernel32.dll', 'COMBASE.DLL', 'dcomp.dll', 'icuuc.dll', 'UIAutomationCore.dll']) {
        assert.match(name, pattern);
    }
    for (const name of ['vcruntime140.dll', 'msvcp140.dll', 'gdiplus.dll', 'icuuc.dll.bak', 'notdcomp.dll']) {
        assert.doesNotMatch(name, pattern);
    }
    assert.deepEqual(
        findRejectedWindowsDlls([
            'kernel32.dll',
            'COMBASE.DLL',
            'dcomp.dll',
            'gdi32.dll',
            'gdiplus.dll',
            'vcruntime140.dll',
            'msvcp140.dll',
            'gdiplus.dll',
        ]),
        ['gdiplus.dll', 'msvcp140.dll', 'vcruntime140.dll'],
    );
});

test('private signing requires a protected hosted drill, with the exact enrolled identity', () => {
    requireSigningRunner(env, 'macOS', 'rehearsal');
    assert.throws(() => requireSigningRunner({ ...env, EVB_RELEASE_TARGET_SHA: '4'.repeat(40) }, 'macOS', 'rehearsal'));
    assert.throws(() => requireSigningRunner({ ...env, GITHUB_SHA: 'x', EVB_RELEASE_TARGET_SHA: 'x' }, 'macOS', 'rehearsal'));
    for (const key of [
        'GITHUB_REF',
        'GITHUB_REF_PROTECTED',
        'GITHUB_SHA',
        'EVB_RELEASE_TARGET_SHA',
        'EVB_RELEASE_DRY_RUN',
        'GITHUB_WORKFLOW_REF',
        'GITHUB_EVENT_NAME',
        'RUNNER_OS',
        'RUNNER_ENVIRONMENT',
        'EVB_RELEASE_CHANNEL',
        'EVB_NATIVE_DRILL',
        'EVB_RELEASE_DESKTOP',
    ]) {
        assert.throws(() => requireSigningRunner({ ...env, [key]: '' }, 'macOS', 'rehearsal'));
    }
    const thumbprint = 'A'.repeat(40);
    const line = '1) ' + thumbprint + ' "Developer ID Application: Test (' + team + ')"';
    assert.equal(selectDeveloperId(line, team), thumbprint);
    assert.throws(() => selectDeveloperId(line, 'ZZZZZ00000'));
    assert.throws(() => selectDeveloperId(line + '\n' + line, team));
    assert.throws(() => selectDeveloperId(line.replace('Application', 'Installer'), team));
    const win = rehearsal('win32', 'x64');
    const enrolled = rehearsal('win32', 'x64', { env: { EVB_WINDOWS_UPDATER_PUBLISHER: 'Example' } });
    const credentials = { ...env, RUNNER_OS: 'Windows', WIN_CSC_LINK: 'test', WIN_CSC_KEY_PASSWORD: 'test' };
    assert.equal(windowsSigning(win, {}), false);
    assert.equal(windowsSigning(enrolled, credentials), true);
    assert.throws(() => windowsSigning(enrolled, {}));
    assert.throws(() => windowsSigning(win, credentials));
    assert.throws(() => windowsSigning(enrolled, { ...credentials, WIN_CSC_KEY_PASSWORD: '' }));
    assert.throws(() => windowsSigning(win, { CSC_LINK: 'unexpected' }));
});
