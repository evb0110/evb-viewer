import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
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
import { linuxFloor, linuxMimeTypes, packagePlan, reserveOutput, updateMetadata, verifyBuild } from './package-plan.mjs';
import { checkShippedNames, nativeSystemDllPattern, windowsSigning } from './package-windows.mjs';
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
        assert.equal(plan.expected.rehearsal, platform !== 'linux');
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

// The macros each Windows setup gets. NSIS stops at a second definition.
const setupMacros = () => {
    const shared = readFileSync(new URL('../../build/installer.nsh', import.meta.url), 'utf8');
    const native = readFileSync(new URL('./windows/stable.nsh', import.meta.url), 'utf8');
    const [common, electron, next] = shared.split(/^!ifndef EVB_NATIVE\n|^!else\n/mu);
    const customInit = electron.slice(0, electron.indexOf('!if '));
    return [common + customInit + next, common + native].map((setup) => {
        const macros = [...setup.matchAll(/^!macro (\w+).*\n([\s\S]*?)^!macroend$/gmu)];
        const names = macros.map(([, name]) => name);
        assert.deepEqual(names, [...new Set(names)]);
        return Object.fromEntries(macros.map(([, name, text]) => [name, text.replace(/^\s*;.*\n/gmu, '')]));
    });
};
const inOrder = (text, steps) => {
    let from = 0;
    for (const step of steps) {
        const found = text.indexOf(step, from);
        assert.ok(found >= 0, `${step} is missing or too early`);
        from = found + step.length;
    }
};

test('setup chooses the folder after scope and elevation, and replaces the app in its own steps', () => {
    const require = createRequire(import.meta.url);
    const templates = path.join(
        path.dirname(createRequire(require.resolve('electron-builder')).resolve('app-builder-lib/package.json')),
        'templates/nsis',
    );
    inOrder(readFileSync(path.join(templates, 'installer.nsi'), 'utf8'), [
        '!insertmacro setInstallModePerAllUsers\n',
        '!include "installSection.nsh"',
    ]);
    inOrder(readFileSync(path.join(templates, 'installSection.nsh'), 'utf8'), [
        '!insertmacro customSectionStart\n',
        'StrCpy $appExe "$INSTDIR',
        '!insertmacro customReplace\n!else\n!insertmacro uninstallOldVersion SHELL_CONTEXT\n',
        '!insertmacro registryAddInstallInfo\n',
        '!insertmacro customInstall\n',
        '!insertmacro customAfterReplace\n',
    ]);
    for (const macros of setupMacros()) {
        assert.match(macros.customInit, /!insertmacro evbLeaveFolder\n/u);
        assert.doesNotMatch(macros.customInit, /\$INSTDIR/u);
        assert.match(macros.customSectionStart, /StrCpy \$INSTDIR "\$R0"/u);
    }
});

test('setup keeps a complete app: the old folder moves aside only for a complete new one', () => {
    for (const { customReplace } of setupMacros()) {
        inOrder(customReplace, [
            '!insertmacro evbRecord "${EVB_REPAIR_KEY}" Aside ',
            '!insertmacro evbFlushRegistry',
            '${if} $evbFlushed == "false"\n    Goto evbNotArmed',
            'kernel32::CreateDirectory',
            'Nsis7z::Extract',
            '${if} $R0 < $R1\n    Goto evbUnpackFailed',
            'File "/oname=$evbStage\\${UNINSTALL_FILENAME}"',
            'IfErrors evbUnpackFailed',
            'Call evbFlushFolder',
            '${if} $evbFlushed == "false"\n    Goto evbUnpackFailed',
            'WriteRegStr SHELL_CONTEXT "${EVB_RUN_ONCE}"',
            '!insertmacro evbFlushRegistry',
            'ReadRegStr $R1 SHELL_CONTEXT "${EVB_RUN_ONCE}"',
            '${orIf} $evbFlushed == "false"',
            'Goto evbNotArmed',
            'Rename "$INSTDIR" "$evbAside"',
            'Rename "$evbStage" "$INSTDIR"',
            'IfErrors 0 evbMoved',
            'Rename "$evbAside" "$INSTDIR"',
            'Quit',
            'evbMoved:',
            '!insertmacro uninstallOldVersion SHELL_CONTEXT',
            '!insertmacro uninstallOldVersion HKEY_CURRENT_USER',
        ]);
        // No file is ever copied over an installed one.
        assert.doesNotMatch(customReplace, /CopyFiles|SetOutPath "?\$INSTDIR/u);
    }
});

test('setup and the uninstaller delete nothing but shipped names, and a user file goes back', (t) => {
    for (const macros of setupMacros()) {
        // No recursive delete at all: a folder goes only once it is empty.
        const script = Object.values(macros).join('\n');
        assert.doesNotMatch(script, /RMDir \/r/u);
        const deletions = Object.entries(macros).flatMap(([name, text]) =>
            [...text.matchAll(/^\s*(Delete .*)/gmu)].map(([, line]) => [name, line]),
        );
        assert.deepEqual(deletions, [
            ['evbForgetRepair', 'Delete /REBOOTOK "$EXEPATH"'],
            ['evbClearFunctions', 'Delete "$evbClearFrom\\$R3"'],
            ['customRemoveFiles', 'Delete "$INSTDIR\\${APP_EXECUTABLE_FILENAME}"'],
        ]);
        inOrder(macros.evbClearFunctions, [
            '!insertmacro evbShippedNames\n    StrCpy $R0 "false"',
            '${if} $R5 != "link"',
            'Call ${UN}evbIsShipped',
            '${if} $R4 == "true"\n        ${andIf} $R5 == "file"\n          Delete',
            '${elseif} $R4 == "false"\n        ${andIf} $evbClearHome != ""',
            'Rename "$evbClearFrom\\$R3" "$evbClearHome\\$R3"',
            // The record goes only with its folder.
            '${if} $R0 == "none"',
            'DeleteRegValue SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R3"',
            '${else}',
            'FileOpen $R0 "$TEMP\\${APP_FILENAME}-setup.log" a',
        ]);
        // The uninstaller of an old version gets an empty folder.
        inOrder(macros.evbHideFolder, ['CreateDirectory "$PLUGINSDIR\\none"', 'InstallLocation "$PLUGINSDIR\\none"']);
        inOrder(macros.customReplace, [
            'evbMoveOther SHELL_CONTEXT $evbOldFolder',
            'uninstallOldVersion SHELL_CONTEXT',
            'evbHideFolder HKCU "$evbAside"',
            'evbMoveOther HKCU $evbUserFolder',
            'uninstallOldVersion HKEY_CURRENT_USER',
        ]);
        inOrder(macros.customSectionStart, [
            'evbChooseFolder:',
            '${andIfNot} ${FileExists} "$INSTDIR\\${APP_EXECUTABLE_FILENAME}"',
            'StrCpy $INSTDIR "$INSTDIR\\${APP_FILENAME}"',
        ]);
    }

    const payload = scratch(t);
    const add = (name) => {
        mkdirSync(path.dirname(path.join(payload, name)), { recursive: true });
        writeFileSync(path.join(payload, name), '');
    };
    for (const identity of ['stable', 'rehearsal']) {
        const options = { platform: 'win32', arch: 'x64', env };
        const plan =
            identity === 'stable'
                ? packagePlan({ ...options, identity, unsigned: true, version: '0.1.638', env: {} })
                : rehearsal('win32', 'x64');
        plan.files.forEach(([, name]) => add(name));
    }
    ['LICENSES.chromium.html', 'locales/ru.pak', 'resources/app.asar', 'resources/THIRD-PARTY-NOTICES.txt'].forEach(add);
    checkShippedNames(payload);
    add('resources/My notes.pdf');
    assert.throws(() => checkShippedNames(payload), /: resources\\My notes\.pdf$/u);
});

test('setup reads its whole record back before it moves anything, and keeps older records', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.evbRecord, [
            'WriteRegStr',
            'ClearErrors',
            'ReadRegStr $R3',
            '${if} ${errors}',
            '${orIf} $R3 S!= "${VALUE}"',
            'StrCpy $evbFlushed "false"',
        ]);
        inOrder(macros.customReplace, [
            'StrCpy $evbFlushed "true"',
            'evbRecord "${EVB_REPAIR_KEY}" Folder "$INSTDIR"',
            'evbRecord "${EVB_REPAIR_KEY}" Aside "$evbAside"',
            'evbRecord "${EVB_FOLDERS_KEY}" "$evbAside" "$INSTDIR"',
            'evbRecord "${EVB_FOLDERS_KEY}" "$evbStage" ""',
            '${if} $evbFlushed == "false"\n    Goto evbNotArmed',
            'Rename "$INSTDIR"',
        ]);
        inOrder(macros.evbMoveOther, ['evbRecord "${EVB_FOLDERS_KEY}" "$R0" "${FOLDER}"', '${if} $evbFlushed == "true"', 'Rename']);
        // The key goes only when it is empty.
        const script = Object.values(macros).join('\n');
        assert.doesNotMatch(script, /DeleteRegKey SHELL_CONTEXT "\$\{EVB_/u);
    }
});

test('Windows starts an all-users repair only from a folder of administrators', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.customReplace, [
            '${if} $installMode == "all"',
            '$PROGRAMFILES64\\${APP_FILENAME}.setup-$evbSuffix',
            'evbRecord "${EVB_FOLDERS_KEY}" "$R2"',
            'kernel32::CreateDirectory(t R2',
            '${if} $R0 = 0',
            'Goto evbNotArmed',
            'kernel32::CopyFile(t "$EXEPATH", t R1, i 1) i .R0',
            '${if} $R0 = 0\n      Goto evbNotArmed',
            'evbFlushFile "$evbSetup"',
            '\'"$evbSetup" ${EVB_REPAIR_ARGUMENTS} $R1\'',
            'WriteRegStr SHELL_CONTEXT "${EVB_RUN_ONCE}"',
        ]);
    }
});

test('an all-users repair leaves the Combine command of another version alone', () => {
    const [, { customInstall }] = setupMacros();
    inOrder(customInstall, [
        '${if} $evbRepair == "false"',
        '${orIf} $installMode != "all"',
        '${orIf} $R0 == \'"$INSTDIR\\${APP_EXECUTABLE_FILENAME}" %*\'',
        'evbRemoveCombine',
    ]);
});

test('a repair restores a moved folder, respects a removal and leaves another user alone', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.customSectionStart, [
            'Rename "$R1" "$R0"',
            '!insertmacro evbClearFolders',
            '"--evb-repair"',
            '${ifNot} ${FileExists} "$R0\\${APP_EXECUTABLE_FILENAME}"',
            '${orIfNot} ${FileExists} "$R1\\*.*"',
            '!insertmacro quitSuccess',
            '${if} $R0 == ""\n      StrCpy $R1 "another user"',
            '${if} $evbRepair == "false"\n    ${orIf} $R0 == $R1\n      ReadRegStr $evbUserFolder HKCU',
        ]);
        assert.match(macros.customReplace, /\$evbUserFolder != ""[\s\S]*uninstallOldVersion HKEY_CURRENT_USER/u);
        assert.match(macros.customUnInstall, /!insertmacro evbCancelRepair\n/u);
        inOrder(macros.customAfterReplace, [
            'evbFlushFile "$INSTDIR\\${UNINSTALL_FILENAME}"',
            'evbFlushKey 0x80000001 "${UNINSTALL_REGISTRY_KEY}"',
            '!insertmacro evbFlushRegistry',
            '${if} $evbFlushed == "true"\n    !insertmacro evbForgetRepair\n',
        ]);
    }
});

// "type source output" takes the output without a dot. A dot after a source, with
// or without a space, makes the System plugin drop the result without an error.
const droppedOutputs = (script) =>
    [...script.matchAll(/^\s*System::Call (['"`])(.*)\1/gmu)]
        .flatMap(([, , call]) => call.slice(call.indexOf('(') + 1).split(/[,()]/u))
        .filter((value) => /^\s*[*&]?[a-z@]\s*[^\s.].*\./iu.test(value.replace(/"[^"]*"/gu, 'text')));

test('setup reads every result of a Windows call', () => {
    for (const broken of ['*p 0 .R3', '*p 0.R3', 'i R1 .R2', 't "a" .R2']) {
        assert.equal(droppedOutputs(`System::Call 'a::B(i 0, ${broken}) i .R0'`).length, 1, broken);
    }
    for (const sound of ['*p .R3', '*p.R3', '*p 0 R3', 't "a.b"', 'i 0x20119']) {
        assert.deepEqual(droppedOutputs(`System::Call 'a::B(i 0, ${sound}) i .R0'`), [], sound);
    }
    for (const file of ['../../build/installer.nsh', './windows/stable.nsh']) {
        assert.deepEqual(droppedOutputs(readFileSync(new URL(file, import.meta.url), 'utf8')), []);
    }
    for (const { evbFlushKey } of setupMacros()) {
        inOrder(evbFlushKey, ['RegOpenKeyEx', '*p .R3) i .R4', 'RegFlushKey(p R3) i .R4', '${if} $R4 != 0', '"false"']);
    }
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
    assert.doesNotMatch(setup, /WriteRegStr .*CombineToPdf/u);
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
