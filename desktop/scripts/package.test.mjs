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
import { macBundleInfo, macDmgOptions, selectDeveloperId, stageLegacyLauncher } from './package-macos.mjs';
import { nativeInstallerNames } from '../../scripts/release/nativeArtifacts.ts';
import { requireSigningRunner } from '../../scripts/release/rehearsal/hostedRunner.ts';
import { reviewEmbeddedAssets } from './notices.mjs';
import { polkitPolicy } from './deb/polkit-policy.mjs';
import { preinst } from './deb/preinst.mjs';
import { prerm } from './deb/prerm.mjs';
import { linuxFloor, linuxMimeTypes, packagePlan, reserveOutput, updateMetadata, verifyBuild } from './package-plan.mjs';
import { checkShippedNames, nativeSystemDllPattern, windowsSigning } from './package-windows.mjs';
import { assembleMacParts, macPartDigest, signedMacPlan, verifyMacPrograms } from './mac-release-parts.mjs';
import { createMinimalPdf, readCheckpoint } from '../../scripts/release/rehearsal/nightlyCheck.mjs';
import { findRejectedWindowsDlls } from './windows-dll-policy.mjs';

const shipping = parse(readFileSync(new URL('../../electron-builder.yml', import.meta.url), 'utf8'));
const version = '0.1.631-nightly.20261220.1';
const team = 'ABCDE12345';
const env = {
    GITHUB_WORKFLOW_REF: 'evb0110/evb-viewer/.github/workflows/release.yml@refs/heads/main',
    GITHUB_EVENT_NAME: 'workflow_dispatch',
    GITHUB_REF: 'refs/heads/main',
    GITHUB_REF_PROTECTED: 'true',
    GITHUB_SHA: '3'.repeat(40),
    EVB_RELEASE_TARGET_SHA: '3'.repeat(40),
    EVB_RELEASE_DRY_RUN: 'false',
    RUNNER_ENVIRONMENT: 'github-hosted',
    RUNNER_OS: 'macOS',
    EVB_RELEASE_CHANNEL: 'nightly',
    EVB_RELEASE_IDENTITY: 'native-nightly',
    EVB_RELEASE_DESKTOP: 'native',
    EVB_RELEASE_VERSION: version,
    EVB_MACOS_DEVELOPER_TEAM_ID: team,
};
const targets = [
    ['darwin', 'arm64'],
    ['linux', 'x64'],
    ['linux', 'arm64'],
    ['win32', 'x64'],
    ['win32', 'arm64'],
];
const osName = { darwin: 'macOS', linux: 'Linux', win32: 'Windows' };
const nightly = (platform, arch, extra = {}) =>
    packagePlan({
        identity: 'native-nightly',
        platform,
        arch,
        version,
        ...extra,
        env: extra.env ?? { ...env, RUNNER_OS: osName[platform] },
    });
const scratch = (t) => {
    const dir = mkdtempSync(path.join(tmpdir(), 'native-package-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    return dir;
};

// The packages stop on an unknown file, and only the breakpoint and the release build them.
test('Mac signing accepts exactly the two selected parts from this attempt and commit', (t) => {
    const root = scratch(t);
    const build = {
        ...env,
        EVB_RELEASE_CHANNEL: 'stable',
        EVB_RELEASE_DRY_RUN: 'true',
        EVB_RELEASE_DESKTOP: 'native',
        EVB_RELEASE_VERSION: '1.2.3',
        GITHUB_RUN_ID: '10',
        GITHUB_RUN_ATTEMPT: '2',
    };
    const plan = packagePlan({ identity: 'stable', version: build.EVB_RELEASE_VERSION, platform: 'darwin', arch: 'arm64', env: build });
    for (const [part, files] of [
        ['app', ['evb-viewer-next', 'evb-update-helper', 'evb-shipit', 'THIRD-PARTY-NOTICES.txt']],
        ['engine', ['evb-engine', 'pdf-print-dialog']],
    ]) {
        const dir = path.join(root, part);
        mkdirSync(dir);
        for (const file of files) {
            writeFileSync(path.join(dir, file), file);
        }
        build['MAC_' + part.toUpperCase() + '_DIGEST'] = macPartDigest(dir, part, plan, build);
    }
    // EVB Viewer Next has no launcher for updates of the Electron app.
    assert.throws(() => macPartDigest(path.join(root, 'app'), 'app', { ...plan, legacyLauncher: undefined }, build), /Unexpected/u);
    const assemble = (overrides = {}) => assembleMacParts(root, path.join(scratch(t), 'bin'), plan, { ...build, ...overrides });
    assemble();
    for (const overrides of [
        { EVB_RELEASE_TARGET_SHA: '4'.repeat(40) },
        { GITHUB_RUN_ATTEMPT: '1' },
        { MAC_ENGINE_DIGEST: '' },
        { MAC_APP_DIGEST: build.MAC_ENGINE_DIGEST },
    ]) {
        assert.throws(() => assemble(overrides), /Mismatched/u);
    }
    const notices = path.join(root, 'app', 'THIRD-PARTY-NOTICES.txt');
    const output = path.join(scratch(t), 'verified');
    assembleMacParts(root, output, plan, build);
    assert.deepEqual(readFileSync(path.join(output, path.basename(notices))), readFileSync(notices));
    writeFileSync(notices, 'wrong font');
    assert.throws(() => assemble(), /Mismatched/u);
    rmSync(notices);
    assert.throws(() => assemble(), /Unexpected/u);
    writeFileSync(notices, path.basename(notices));
    const engine = path.join(root, 'engine', 'evb-engine');
    writeFileSync(engine, 'changed');
    assert.throws(() => assemble(), /Mismatched/u);
    rmSync(engine);
    assert.throws(() => assemble(), /Unexpected/u);
});

test('signed Mac verification runs without node_modules and checks both programs strictly', (t) => {
    const plan = signedMacPlan(env, 'darwin', 'arm64');
    assert.equal(plan.executable, 'EVB Viewer');
    assert.equal(plan.helper, 'evb-update-helper');
    assert.throws(() => signedMacPlan({ ...env, EVB_RELEASE_DRY_RUN: 'true' }, 'darwin', 'arm64'), /Nightly/u);
    assert.throws(() => signedMacPlan({ ...env, EVB_MACOS_DEVELOPER_TEAM_ID: 'bad' }, 'darwin', 'arm64'), /Developer ID/u);
    const stableEnv = {
        ...env,
        EVB_RELEASE_CHANNEL: 'stable',
        EVB_RELEASE_IDENTITY: 'stable',
        EVB_RELEASE_VERSION: '0.2.8',
        EVB_RELEASE_DRY_RUN: 'true',
    };
    assert.equal(signedMacPlan(stableEnv, 'darwin', 'arm64').version, '0.2.8');

    if (process.platform === 'win32') {
        return;
    }
    const dir = scratch(t);
    const writeFake = (name, info, versionText) => {
        const script = path.join(dir, name);
        writeFileSync(
            script,
            `#!/bin/sh\nif [ "$1" = "--version" ]; then printf '%s\\n' '${versionText}'; else printf '%s\\n' '${JSON.stringify(info)}'; fi\n`,
            { mode: 0o755 },
        );
    };
    const baseInfo = { ...plan.expected, fixture: false, debug: false };
    writeFake('EVB Viewer', { ...baseInfo, binary: 'evb-viewer-next' }, version);
    writeFake('evb-update-helper', { ...baseInfo, binary: 'evb-update-helper' }, version);
    verifyMacPrograms(plan, dir, plan.executable);
    writeFake('EVB Viewer', { ...baseInfo, binary: 'evb-viewer-next', extra: 1 }, version);
    assert.throws(() => verifyMacPrograms(plan, dir, plan.executable), /unexpected build info keys/u);
    writeFake('EVB Viewer', { ...baseInfo, binary: 'evb-viewer-next' }, '0.0.0');
    assert.throws(() => verifyMacPrograms(plan, dir, plan.executable), /Wrong Mac viewer version/u);
});

test('nightlyCheck.mjs builds a valid PDF and reads durable checkpoints without node_modules', async (t) => {
    const dir = scratch(t);
    const pdfPath = path.join(dir, 'nightly check.pdf');
    const bytes = createMinimalPdf('Nightly check');
    writeFileSync(pdfPath, bytes);
    assert.match(bytes.toString('utf8'), /^%PDF-1\.4\n/u);
    assert.match(bytes.toString('utf8'), /\(Nightly check\) Tj/u);
    assert.match(bytes.toString('utf8'), /startxref\n\d+\n%%EOF\n$/u);

    const docDir = path.join(dir, 'document-store', 'documents', 'doc-1');
    mkdirSync(docDir, { recursive: true });
    writeFileSync(
        path.join(docDir, 'manifest.json'),
        JSON.stringify({ version: 1, ext: 'pdf', next: 2, history: [], destination: pdfPath, drafts: 'drafts-1.json' }),
    );
    writeFileSync(
        path.join(docDir, 'drafts-1.json'),
        JSON.stringify({
            annotationRecovery: {
                artifactId: 'document-drafts',
                workingByteRevision: 'rev-1',
                payload: {
                    version: 3,
                    drafts: [{ annotationId: 'n1', kind: 'note', text: '2' }],
                    entities: [{ identity: { id: 'n1' }, kind: 'note', contents: '2' }],
                },
            },
        }),
    );
    const open = await readCheckpoint(dir, pdfPath, { draft: '2' });
    assert.equal(open?.annotation, 'n1');
    assert.equal(open?.kind, 'note');
    writeFileSync(
        path.join(docDir, 'drafts-1.json'),
        JSON.stringify({
            annotationRecovery: {
                artifactId: 'document-drafts',
                workingByteRevision: 'rev-2',
                payload: {
                    version: 3,
                    drafts: [],
                    entities: [{ identity: { id: 'n1' }, kind: 'note', contents: '2' }],
                },
            },
        }),
    );
    const committed = await readCheckpoint(dir, pdfPath, { annotation: 'n1', kind: 'note', text: '2' });
    assert.equal(committed?.annotation, 'n1');
});

test('the package notices know every file the desktop sources embed', () => {
    reviewEmbeddedAssets();
});

test('native Nightly installs as EVB Viewer and only signs on its own protected dispatch', () => {
    const release = '0.2.1-nightly.20261226.10';
    const hosted = {
        ...env,
        EVB_RELEASE_VERSION: release,
        EVB_RELEASE_DRY_RUN: 'false',
        EVB_RELEASE_DESKTOP: 'native',
        EVB_RELEASE_IDENTITY: 'native-nightly',
    };
    const options = { platform: 'darwin', arch: 'arm64', version: release, identity: 'native-nightly', env: hosted };
    const plan = packagePlan(options);
    const stable = packagePlan({ ...options, version: '0.2.0', identity: 'stable', unsigned: true, env: {} });
    for (const key of ['appId', 'packageName', 'productName', 'files', 'prefix', 'helper', 'legacyLauncher']) {
        assert.deepEqual(plan[key], stable[key]);
    }
    assert.equal(plan.expected.distribution, 'stable');
    assert.equal(plan.expected.macTeam, team);
    assert.equal(plan.signed, true);
    const info = macBundleInfo(plan, shipping);
    assert.equal(info.CFBundleIdentifier, 'com.evb.viewer');
    assert.equal(info.CFBundleShortVersionString, release);
    assert.deepEqual(info.CFBundleDocumentTypes, macBundleInfo(stable, shipping).CFBundleDocumentTypes);
    assert.throws(() => packagePlan({ ...options, identity: 'nightly' }));
    assert.throws(() => packagePlan({ ...options, env: { ...hosted, EVB_RELEASE_IDENTITY: 'nightly' } }));
    assert.throws(() => packagePlan({ ...options, unsigned: true }));
});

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

test('the Mac bundle names every language of the app', () => {
    const require = createRequire(import.meta.url);
    const builder = createRequire(createRequire(require.resolve('electron-builder')).resolve('app-builder-lib'));
    const plist = builder('plist');
    const info = plist.parse(plist.build(macBundleInfo(nightly('darwin', 'arm64'), shipping)));
    assert.equal(info.CFBundleDevelopmentRegion, 'en');
    // The Store package names the same languages with their regions.
    const store = shipping.appx.languages.map((language) => (language.startsWith('pt-') ? language : language.split('-')[0]));
    assert.deepEqual(info.CFBundleLocalizations.toSorted(), store.toSorted());
});

test('Next can open every Stable file type and never claims to be its default', () => {
    const extensions = shipping.fileAssociations.map(({ ext }) => ext);
    const info = macBundleInfo(packagePlan({ platform: 'darwin', arch: 'arm64', developmentVersion: '0.1.0', env }), shipping);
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
// Every language that electron-builder gives the setup.
const setupBuilder = () => {
    const require = createRequire(import.meta.url);
    return createRequire(createRequire(require.resolve('electron-builder')).resolve('app-builder-lib'));
};
const setupLanguages = () => {
    const { createAddLangsMacro, LangConfigurator } = setupBuilder()('./targets/nsis/nsisLang.js');
    let languages;
    createAddLangsMacro(
        { macro: (_, lines) => (languages = lines.map((line) => line.match(/"(\w+)"/u)[1].toUpperCase())) },
        new LangConfigurator({}),
    );
    return languages;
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
    for (const { customReplace, evbArm, evbEndSetup, evbTakeBack } of setupMacros()) {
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
            'Call evbCheckPackage',
            '${if} $R0 != "true"\n    Goto evbUnpackFailed',
            'evbRecord "${EVB_REPAIR_KEY}" NewApp "$R1"',
            '${if} $installMode != "all"\n  ${andIf} $evbRepair == "false"',
            'DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Tries',
            '!insertmacro evbArm SHELL_CONTEXT "" "${EVB_REPAIR_ENTRY}" "${EVB_REPAIR_ARGUMENTS}"\n',
            '!insertmacro evbFlushRegistry',
            '${if} $evbFlushed == "false"',
            'Goto evbNotArmed',
            'Rename "$INSTDIR" "$evbGone"',
            'Rename "$evbStage" "$INSTDIR"',
            'IfErrors 0 evbMoved',
            'Push "$evbGone"\n    Push "$evbGone"\n    Call evbRunsIn\n    Pop $R0\n    ${if} $R0 != "true"',
            'Rename "$evbGone" "$INSTDIR"',
            'evbStop:\n  !insertmacro evbEndSetup\n',
            'evbMoved:',
            '!insertmacro evbAwaitPackage',
            '!insertmacro evbProve "$INSTDIR"',
            // A damaged new version makes way for the complete old one, with a message.
            '!insertmacro evbTakeBack\n    Goto evbDamaged',
        ]);
        inOrder(evbTakeBack, ['evbRecord "${EVB_REPAIR_KEY}" Damaged "$R1"', 'Call evbPutBack']);
        // The record goes only for a version that is proven in place.
        inOrder(evbEndSetup, [
            '!insertmacro evbProve "$INSTDIR"',
            '${if} $evbProven == "true"\n',
            '!insertmacro evbForgetRepair\n  ${else}\n    !insertmacro evbGiveUp',
            'SetErrorLevel $evbExit\n  Quit',
        ]);
        inOrder(evbArm, ['WriteRegStr', 'ReadRegStr', '${if} $R1 != $R2', 'StrCpy $evbFlushed "false"']);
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
            ['evbClearFunctions', 'Delete "$evbClearFrom\\$R3"'],
            // The program of a recorded folder, before anything else in it.
            ['evbClearFunctions', 'Delete "$R3\\${APP_EXECUTABLE_FILENAME}"'],
            // The file of Windows' own making that proves the disk is written.
            ['evbClearFunctions', 'Delete "$R0"'],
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
            'Call evbGoBack',
            '${if} $R0 == "none"',
            'GetTempFileName $R0 "$R3\\.."',
            'Call ${UN}evbFlushFile',
            '${if} $evbFlushed == "true"\n            DeleteRegValue SHELL_CONTEXT "${EVB_BACK_KEY}" "$R3"',
            'DeleteRegValue SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R3"',
            '${if} $R0 != ""',
            'FileOpen $R0 "$TEMP\\${APP_FILENAME}-setup.log" a',
        ]);
        // The uninstaller of an old version runs only once the registry proves that
        // it gets an empty folder. Otherwise the version returns.
        inOrder(macros.evbRemoveOther, [
            'InstallLocation "$PLUGINSDIR\\none"',
            'ReadRegStr $R1 ${ROOT} "${INSTALL_REGISTRY_KEY}" InstallLocation',
            '${andIf} $R1 S== "$PLUGINSDIR\\none"',
            'StrCpy $evbHidden "true"',
            '${if} $evbHidden == "true"',
            'Call uninstallOldVersion',
            'Call evbGoBack',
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
    nightly('win32', 'x64').files.forEach(([, name]) => add(name));
    ['LICENSES.chromium.html', 'locales/ru.pak', 'resources/app.asar', 'resources/THIRD-PARTY-NOTICES.txt'].forEach(add);
    checkShippedNames(payload);
    add('resources/My notes.pdf');
    assert.throws(() => checkShippedNames(payload), /: resources\\My notes\.pdf$/u);
});

test('setup knows every file of its package by size and hash', (t) => {
    const { packageMacro } = createRequire(import.meta.url)('../../build/package-files.cjs');
    const folder = scratch(t);
    assert.throws(() => packageMacro('files', folder), /empty/u);
    mkdirSync(path.join(folder, 'resources'));
    writeFileSync(path.join(folder, 'evb-engine.exe'), 'engine');
    writeFileSync(path.join(folder, 'resources', 'a$b.txt'), '');
    const hash = (text) => createHash('sha256').update(text).digest('hex');
    assert.equal(
        packageMacro('files', folder),
        [
            '!macro files',
            `  !insertmacro evbPackageFile "evb-engine.exe" 6 ${hash('engine')}`,
            `  !insertmacro evbPackageFile "resources\\a$$b.txt" 0 ${hash('')}`,
            '!macroend\n',
        ].join('\n'),
    );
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
            'evbRecord "${EVB_FOLDERS_KEY}" "$evbGone" "$INSTDIR"',
            'evbRecord "${EVB_FOLDERS_KEY}" "$evbStage" ""',
            '${if} $evbFlushed == "false"\n    Goto evbNotArmed',
            'Rename "$INSTDIR"',
        ]);
        inOrder(macros.evbRemoveOther, [
            'evbRecord "${EVB_FOLDERS_KEY}" "$R0" "${FOLDER}"',
            'evbRecord "${EVB_BACK_KEY}" "$R0" "$R1"',
            '${if} $evbFlushed == "true"',
            'Rename',
            // The way back is given up only after the uninstaller has succeeded.
            'Call uninstallOldVersion',
            '${if} $evbHidden == "true"\n          DeleteRegValue ${ROOT} "${EVB_BACK_KEY}"',
            'Call evbGoBack',
        ]);
        // The key goes only when it is empty. /ifempty alone deletes values.
        inOrder(macros.evbDropEmptyKey, ['EnumRegValue', '${if} $0 == ""', 'DeleteRegKey /ifempty']);
        const others = Object.entries(macros).filter(([name]) => name !== 'evbDropEmptyKey');
        assert.ok(others.every(([, text]) => !text.includes('/ifempty')));
        const script = Object.values(macros).join('\n');
        assert.doesNotMatch(script, /DeleteRegKey SHELL_CONTEXT "\$\{EVB_/u);
    }
});

test('nothing starts by itself with administrator rights', () => {
    for (const macros of setupMacros()) {
        const script = Object.values(macros).join('\n');
        const entries = script.split('\n').filter((line) => /WriteReg.*EVB_(RUN_ONCE|REPAIR_ENTRY|AGAIN_ENTRY|ASK_ENTRY)/u.test(line));
        assert.deepEqual(
            entries.map((line) => line.trim()),
            ['WriteRegStr ${ROOT} "${PREFIX}${EVB_RUN_ONCE}" "${ENTRY}" "$R2"'],
        );
        assert.match(macros.evbArm, /\$\{ARGUMENTS\} \/currentuser/u);
        // In the hive of a person setup for all users writes only a notice, and it does so
        // before its record changes.
        const raised = script.split('\n').filter((line) => /insertmacro evbArm (?!SHELL_CONTEXT)/u.test(line));
        assert.deepEqual(
            raised.map((line) => line.trim()),
            ['!insertmacro evbArm HKU "$evbPerson\\" "${EVB_ASK_ENTRY}" "--evb-unfinished=all"'],
        );
        inOrder(macros.customReplace, [
            '${if} $installMode == "all"\n      !insertmacro evbRetireOther',
            '${if} $installMode != "all"\n  ${andIf} $evbRepair == "false"\n    DeleteRegValue',
            '!insertmacro evbArm SHELL_CONTEXT',
        ]);
        inOrder(macros.preInit, ['HKLM "${EVB_REPAIR_KEY}" Folder', '${if} $R1 == ""', 'quitSuccess', 'evbShowUnfinished']);
        inOrder(macros.evbForgetEntries, [
            'evbDropEntries SHELL_CONTEXT',
            '${if} $evbPerson != ""',
            'HKU "$evbPerson\\${EVB_RUN_ONCE}" "${EVB_ASK_ENTRY}"',
        ]);
        // The record of a person gives no permission to a process with more rights.
        inOrder(headerPart(macros, 'evbAskRecord'), ['"hand"', 'Call evbIsRaised', '${orIf} $R2 == "true"\n        Return', 'Repair']);
        inOrder(macros.customSectionStart, ['Call evbIsRaised', '${andIf} $R2 == "false"', 'Call evbPutBack']);
        inOrder(macros.evbClearFunctions, [
            'StrCpy $R1 2\n',
            '${andIf} $installMode != "all"\n      StrCpy $R0 "true"',
            'Function ${UN}evbClearFolders',
            'Call ${UN}evbIsRaised',
            'Goto evbCleared',
            'EnumRegValue',
        ]);
        inOrder(macros.evbDropEntries, [
            '${ROOT} "${PREFIX}${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}"',
            '${ROOT} "${PREFIX}${EVB_RUN_ONCE}" "${EVB_AGAIN_ENTRY}"',
        ]);
    }
});

test('the last page says in every setup language that the version of the user is still there', () => {
    const languages = setupLanguages();
    const page = readFileSync(
        path.join(path.dirname(setupBuilder().resolve('app-builder-lib/package.json')), 'templates/nsis/assistedInstaller.nsh'),
        'utf8',
    );
    const startApp = (text) => text.match(/Function StartApp[\s\S]*?FunctionEnd/u)[0].replace(/^\s+/gmu, '');
    for (const macros of setupMacros()) {
        const messages = [...macros.evbMessages.matchAll(/LangString evbOwnStays \$\{LANG_(\w+)\} "([^"]+)"/gu)];
        assert.deepEqual(messages.map(([, language]) => language).sort(), [...languages].sort());
        assert.equal(new Set(messages.map(([, , text]) => text)).size, messages.length);
        for (const [, language, text] of messages) {
            assert.ok(text.includes('$evbOwnName') && text.length < 320, language);
        }
        // The page of electron-builder is replaced, so its function must stay the same.
        assert.equal(startApp(macros.customFinishPage), startApp(page));
        inOrder(macros.customFinishPage, ['MUI_PAGE_CUSTOMFUNCTION_SHOW evbShowOwnVersion', 'MUI_PAGE_FINISH']);
        // Only for a version the person at the computer had, and still has.
        inOrder(macros.customHeader, [
            'Function evbShowOwnVersion',
            '${if} $evbUserFolder != ""',
            'ReadRegStr $R0 HKU "$evbUser\\${INSTALL_REGISTRY_KEY}" InstallLocation',
            '${if} $R0 != ""',
            '$(evbOwnStays)',
            'FunctionEnd',
        ]);
        assert.doesNotMatch(
            macros.customHeader.match(/Function evbShowOwnVersion[\s\S]*?FunctionEnd/u)[0],
            /MessageBox|SetErrorLevel|Quit/u,
        );
    }
});

test('setup touches the Combine command only where it is registered or for its own folder', () => {
    const [electron, native] = setupMacros();
    assert.match(native.customInstall, /WriteRegStr SHELL_CONTEXT "\$\{EVB_COMBINE_KEY\}\\command"/u);
    assert.doesNotMatch(native.customInstall, /WriteRegStr HKCU|DeleteRegKey/u);
    inOrder(native.customInstall, ['${if} $installMode == "all"', 'evbRemoveCombine HKCU "$INSTDIR"', '${endIf}']);
    inOrder(native.customUnInstall, ['evbCancelRepair', 'evbRemoveCombine SHELL_CONTEXT "$INSTDIR"', 'evbRemoveCombine HKCU "$INSTDIR"']);
    // The whole quoted path decides: C:\\Apps\\EVB is not C:\\Apps\\EVB2.
    inOrder(electron.evbRemoveCombine, [
        '\'"${FOLDER}\\${APP_EXECUTABLE_FILENAME}"\'',
        'StrCpy $R0 $R0 $R2',
        '${if} $R0 == $R1',
        'DeleteRegKey',
    ]);
});

test('setup for all users leaves the version of a person to that person', () => {
    for (const macros of setupMacros()) {
        assert.doesNotMatch(macros.customReplace, /HKEY_CURRENT_USER|HKCU "\$\{(UN)?INSTALL_/u);
        inOrder(macros.customSectionStart, [
            'Call evbPersonSid',
            'ReadRegStr $evbUserFolder HKU "$evbPerson',
            'StrCpy $INSTDIR "$PROGRAMFILES64\\${APP_FILENAME}"',
        ]);
        const removal = macros.customHeader.slice(macros.customHeader.indexOf('Function evbRemoveUserVersion'));
        inOrder(removal, [
            'Call evbOwnSid',
            'ReadRegStr $R2 HKLM "${EVB_REPAIR_KEY}" User',
            '${if} $R0 != "false"',
            '${orIf} $R1 != $R2\n        Return',
            'Call evbClearFolders',
            'ReadRegStr $R0 HKLM "${INSTALL_REGISTRY_KEY}" InstallLocation',
            'evbRemoveOther HKCU HKEY_CURRENT_USER $evbUserFolder',
        ]);
        inOrder(macros.customAfterReplace, ['StdUtils.ExecShellAsUser', '"--evb-user', 'evbForgetRepair']);
        // An administrator whose token has no pair is no ordinary user either.
        const rights = macros.customHeader.slice(macros.customHeader.indexOf('Function evbOwnSid'));
        inOrder(rights, ['StrCpy $R4 "true"', 'i 20,', 'IsUserAnAdmin() i .R1', '${andIf} $R3 = 0', '${andIf} $R1 = 0', '"false"']);
    }
});

test('the folder just set aside is cleared before an older one', () => {
    for (const macros of setupMacros()) {
        const clearing = macros.evbClearFunctions.slice(macros.evbClearFunctions.indexOf('evbClearFolders'));
        inOrder(clearing, [
            'ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside',
            'StrCpy $evbClearFirst "true"',
            'StrCpy $evbClearFirst "false"',
            '${if} $R5 == $evbClearFirst',
        ]);
        inOrder(macros.evbForgetRepair, ['!insertmacro evbClearFolders', 'DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside']);
    }
});

test('setup deletes nothing beside a program that runs, and asks to close it', () => {
    for (const macros of setupMacros()) {
        const clearing = macros.evbClearFunctions.slice(macros.evbClearFunctions.indexOf('Function ${UN}evbClearFolders'));
        // Nothing is deleted through a link, and only a proven absence frees the rest.
        inOrder(clearing, [
            '!insertmacro evbFileType $R0\n          ${if} $R0 == "folder"\n',
            // Only the version that setup has recorded for this very folder.
            'Call ${UN}evbMayClear',
            '${if} $R5 == "true"',
            '"clear $R5"',
            'evbFlushRegistry',
            '${if} $evbFlushed == "true"\n                Delete "$R3\\${APP_EXECUTABLE_FILENAME}"',
            '!insertmacro evbFileType $R5',
            '${if} $R5 == "none"\n',
            'Call ${UN}evbClearFolder\n',
            '${endIf}\n          ${endIf}\n',
        ]);
        assert.equal(clearing.split('Delete "$R3\\').length, 2);
        inOrder(macros.customSectionStart, [
            'Rename "$R1" "$R0"',
            '${ifNot} ${FileExists} "$R0\\*.*"\n    ${andIf} ${FileExists} "$R1\\*.*"',
            '!insertmacro evbAskToClose evbReturn',
            'evbClearAgain:\n    !insertmacro evbClearFolders',
            '${if} ${FileExists} "$R3\\${APP_EXECUTABLE_FILENAME}"',
            'Call evbIsRunning',
            '!insertmacro evbAskToClose evbClearAgain',
        ]);
        inOrder(macros.evbAskToClose, [
            '"$(appCannotBeClosed)$\\r$\\n$\\r$\\n$(evbElsewhere)" /SD IDCANCEL IDRETRY ${AGAIN}',
            'evbGiveUp',
            'SetErrorLevel ${EVB_IN_USE}',
            'Quit',
        ]);
    }
});

test('a repair that gives up runs again at the next sign-in, five times in all', () => {
    for (const macros of setupMacros()) {
        // Windows deletes the entry that has run, so the next one has the other name.
        inOrder(macros.customSectionStart, [
            'evbReadCommand "--evb-repair" "${EVB_AGAIN_ENTRY}"',
            'evbReadCommand "--evb-repeat" "${EVB_REPAIR_ENTRY}"',
            'StrCpy $evbFlushed "true"',
            'evbRecord "${EVB_REPAIR_KEY}" Tries "$R4"',
            '${if} $R4 >= ${EVB_REPAIR_TRIES}',
            '${orIf} $evbFlushed == "false"\n      StrCpy $evbLast "true"',
            '${elseif} $R5 == "${EVB_AGAIN_ENTRY}"',
            'evbArm SHELL_CONTEXT "" "${EVB_AGAIN_ENTRY}" "${EVB_AGAIN_ARGUMENTS}"',
            'evbArm SHELL_CONTEXT "" "${EVB_REPAIR_ENTRY}" "${EVB_REPAIR_ARGUMENTS}"',
            '!insertmacro evbFlushRegistry\n    ${if} $evbFlushed == "false"\n      StrCpy $evbLast "true"',
            'Rename "$R1" "$R0"',
        ]);
        assert.match(macros.evbForgetApp, /EVB_REPAIR_KEY\}" Tries/u);
    }
});

test('a damaged new version goes only for a proven old one, and never a version of somebody else', () => {
    for (const macros of setupMacros()) {
        const back = macros.customHeader.match(/Function evbPutBack[\s\S]*?FunctionEnd/u)[0];
        inOrder(back, [
            'OldApp',
            'Push "$R1"\n      Push "$R4"\n      Call evbJudge\n      Pop $R3\n',
            // One that cannot be read returns only if this very process has moved it there.
            '${if} $R3 == "unreadable"\n      ${andIf} $R1 == $evbMoved',
            '${if} $R3 == "same"',
            'evbAllow "$R2" $R4',
            'evbRecord "${EVB_FOLDERS_KEY}" "$R2" "$R0"',
            '!insertmacro evbFlushRegistry\n        ${if} $evbFlushed == "true"',
            // Windows moves the folder of the native app although it runs.
            'Push "$R0"\n            Push "$R1"\n            Call evbRunsIn\n            Pop $R3\n            ${if} $R3 != "true"',
            'Rename "$R0" "$R2"',
            'Rename "$R1" "$R0"',
            // Not put back in time: the half app returns, as there is no other.
            'Rename "$R2" "$R0"',
        ]);
        inOrder(macros.customSectionStart, [
            'ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Damaged',
            'ReadRegStr $R2 SHELL_CONTEXT "${EVB_REPAIR_KEY}" DisplayVersion',
            'ReadRegStr $R5 SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" DisplayVersion',
            '${if} $R2 == $R5\n            ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp',
            'Call evbJudge\n          Pop $R3',
            '${if} $R3 == "same"\n        Push "$R0"',
            'Call evbPutBack',
            'evbReturn:',
        ]);
        inOrder(macros.customReplace, [
            'evbDamaged:\n  MessageBox',
            'evbStop:',
            // It names what is in place until that has gone.
            'evbMoved:',
            'DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Damaged',
        ]);
        assert.match(macros.evbForgetApp, /EVB_REPAIR_KEY\}" Damaged/u);
        // A file held for a moment is not a damaged version.
        inOrder(macros.evbAwaitPackage, ['Call evbCheckPackage', '${orIf} $R4 >= 5', 'Sleep 1000']);
        // After a cut too, only the check of every file proves a new version.
        inOrder(macros.evbProve, [
            '" NewApp\n  Push "${FOLDER}"\n  Push "$R4"\n  Call evbJudge',
            '${if} $R3 == "same"\n    Push "${FOLDER}"\n    Call evbCheckPackage\n    Pop $evbProven\n  ${else}',
            '" OldApp\n',
        ]);
        inOrder(macros.customSectionStart, ['!insertmacro identify_package', '!insertmacro evbProve "$R0"']);
    }
});

test('a second try that fails keeps the way back to the complete old version', () => {
    for (const macros of setupMacros()) {
        const back = macros.customHeader.match(/Function evbPutBack[\s\S]*?FunctionEnd/u)[0];
        // A folder left under the usual name is no reason to give up.
        inOrder(back, [
            '${DoWhile} ${FileExists} "$R2"',
            'StrCpy $R2 "$R0.new-$R4"',
            'Call evbJudge',
            '${if} $R3 == "same"',
            'Rename "$R0" "$R2"',
        ]);
        inOrder(macros.customSectionStart, ['Call evbPutBack', '${if} $R2 != "true"', 'evbRecord "${EVB_REPAIR_KEY}" Damaged "$R4"']);
        inOrder(macros.customReplace, [
            'StrCpy $evbAside "$evbGone"',
            '${if} $evbUnproven == "false"',
            '" Aside\n',
            '" OldApp\n',
            // Only a version that was read and is another one loses its place in the record.
            'Push "$R2"\n      Push "$R3"\n      Call evbJudge',
            '${if} $R0 != "other"\n        StrCpy $evbAside "$R2"\n        StrCpy $evbKnown "true"',
            '${if} $evbKnown == "true"\n        StrCpy $R1 "$R3"',
            'evbRecord "${EVB_REPAIR_KEY}" Aside "$evbAside"',
            'evbRecord "${EVB_REPAIR_KEY}" OldApp "$R1"',
            // The entries in the record are still those of the old version.
            '${if} $evbKnown == "false"\n',
            '!insertmacro evbKeepEntry DisplayName',
        ]);
        const shared = (name) => macros.evbClearFunctions.match(new RegExp(`Function \\$\\{UN\\}${name}\\n[\\s\\S]*?FunctionEnd`, 'u'))[0];
        // What cannot be read is unknown, and that never proves anything.
        inOrder(shared('evbMeasure'), ['${if} $R4 != "none"', 'IntOp $R1 $R1 + 1', '${if} ${errors}\n          StrCpy $evbUnread "true"']);
        inOrder(shared('evbReceipt'), [
            '${if} $evbUnread == "false"',
            '${andIf} $R2 = 64',
            'StrCpy $R3 "unknown"',
            '${if} $R4 >= 5',
            'Sleep 1000',
        ]);
        inOrder(shared('evbJudge'), [
            '${orIf} $R1 == ""\n      StrCpy $R0 "other"',
            '${elseif} $R0 == "unknown"\n    ${orIf} $R1 == "unknown"\n    ${orIf} $R2 == "|"\n      StrCpy $R0 "unreadable"',
            '${elseif} $R0 == $R1\n      StrCpy $R0 "same"',
        ]);
        inOrder(shared('evbMayClear'), [
            '"stage"',
            'Call ${UN}evbJudge',
            '${if} $R1 == "same"\n        StrCpy $R0 "true"',
            '${andIf} $R2 == "clear "',
        ]);
        const header = (name) => headerPart(macros, name);
        // Nothing moves while the app is open there.
        inOrder(macros.customSectionStart, [
            'evbReturn:',
            'Push "$R1"\n      Push "$R1"\n      Call evbRunsIn',
            // It has to be the recorded version at that moment too.
            'Call evbJudge',
            '${if} $R4 != "same"',
            '!insertmacro evbLeaveToPerson',
            'Goto evbStaysAside',
            'Rename "$R1" "$R0"',
            '!insertmacro evbAskToClose evbReturn',
        ]);
        inOrder(header('evbPutBack'), [
            '${if} $R4 >= 15',
            'Push "$R2"\n                Push "$R2"\n                Call evbRunsIn',
            'StrCpy $evbExit ${EVB_IN_USE}\n                ${else}\n                  Rename "$R2" "$R0"',
        ]);
        // A short name is another spelling of the same program, and doubt means open.
        inOrder(header('evbIsOurs'), ['Call evbRealPath', 'StrCpy $R1 "maybe"', '${andIf} $R3 == $R2', 'StrCpy $R1 "true"']);
        inOrder(header('evbGoBack'), ['Call evbRunsIn', 'Rename "$R0" "$R1"']);
        inOrder(macros.evbTakeAway, ['Call evbRunsIn', 'Rename "$INSTDIR" "$evbStage"']);
    }
});

test('a file lost after the new version is registered ends setup like an earlier loss', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.customAfterReplace, [
            '!insertmacro evbProve "$INSTDIR"',
            '!insertmacro evbForgetRepair\n',
            '\n  ${else}\n    ${if} $evbProven == "false"\n',
            '!insertmacro evbTakeBack',
            '!insertmacro evbEndSetup',
        ]);
        // The list of Windows names the version that is there.
        const back = macros.customHeader.match(/Function evbPutBack[\s\S]*?FunctionEnd/u)[0];
        for (const [type, name] of [
            ['Str', 'DisplayName'],
            ['Str', 'DisplayVersion'],
            ['Str', 'DisplayIcon'],
            ['DWORD', 'EstimatedSize'],
        ]) {
            inOrder(macros.customReplace, [`!insertmacro evbKeepEntry ${name}\n`, 'evbFlushRegistry', 'Rename "$INSTDIR" "$evbGone"']);
            assert.ok(macros.evbReturnEntries.includes(`!insertmacro evbReturnEntry ${type} ${name}\n`));
            assert.ok(macros.evbForgetApp.includes(`"\${PREFIX}\${EVB_REPAIR_KEY}" ${name}\n`));
        }
        inOrder(back, ['!insertmacro evbReturnEntries\n', 'evbFlushRegistry', 'Rename "$R0" "$R2"']);
    }
});

test('a version in another folder goes only after the last check of the new one', () => {
    for (const macros of setupMacros()) {
        // Until then it is neither moved nor unregistered, and a later setup knows it.
        assert.doesNotMatch(macros.customReplace, /insertmacro evbRemoveOther/u);
        inOrder(macros.customReplace, [
            'evbRecord "${EVB_REPAIR_KEY}" Other "$evbOldFolder"',
            '!insertmacro evbFlushRegistry',
            'Rename "$evbStage" "$INSTDIR"',
        ]);
        inOrder(macros.customSectionStart, [
            'ReadRegStr $evbOldFolder SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation',
            'ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Other',
            '${andIf} $R0 != $INSTDIR',
            'StrCpy $evbOldFolder $R0',
        ]);
        assert.match(macros.evbForgetApp, /EVB_REPAIR_KEY\}" Other/u);
        inOrder(macros.customAfterReplace, [
            '!insertmacro evbAwaitPackage',
            '!insertmacro evbProve "$INSTDIR"',
            '${if} $evbFlushed == "true"\n  ${andIf} $evbProven == "true"\n  ${andIf} $evbOldElsewhere == "true"',
            '!insertmacro evbAccept\n    ${if} $evbFlushed == "true"\n      !insertmacro evbRemoveOther',
            // The old uninstaller has taken the entries of both.
            '!insertmacro evbRegister $INSTDIR',
            '!insertmacro evbFlushRegistry',
            '!insertmacro evbForgetRepair',
            // The last check has failed: the entries lead back before the new one goes.
            '${if} $evbProven == "false"\n',
            // A registered version of this folder comes first, if it returns whole.
            '${if} ${FileExists} "$evbAside"\n          !insertmacro evbTakeBack\n          !insertmacro evbProve "$INSTDIR"',
            '${if} $evbProven == "false"\n        ${orIf} $evbOwnRegistered == "false"',
            '!insertmacro evbRegister $evbOldFolder',
            '!insertmacro evbReturnEntries',
            '!insertmacro evbFlushRegistry',
            '${andIfNot} ${FileExists} "$evbAside"\n          !insertmacro evbTakeAway',
            '!insertmacro evbEndSetup',
        ]);
        // A current folder cannot be renamed.
        assert.match(macros.customAfterReplace, /^(?:\s*;.*\n)*\s*!insertmacro evbLeaveFolder\n/u);
        inOrder(macros.evbRegister, [
            'Push $INSTDIR',
            'StrCpy $INSTDIR "${FOLDER}"',
            'StrCpy $appExe',
            'SetOutPath "$INSTDIR"',
            '!insertmacro registryAddInstallInfo',
            '!insertmacro addStartMenuLink',
            '!insertmacro addDesktopLink',
            '!insertmacro evbLeaveFolder',
            '!insertmacro registerFileAssociations',
            '!insertmacro customInstall',
            'Pop $INSTDIR',
        ]);
    }
});

test('a failed flush never makes a good new version look unfinished', () => {
    for (const macros of setupMacros()) {
        // A program that runs, such as an MCP proxy, cannot be opened for writing. So every
        // file is written through before the move, and the program is only read after it.
        inOrder(macros.customReplace, [
            'Push "$evbStage"\n  Call evbFlushFolder\n  ${if} $evbFlushed == "false"\n    Goto evbUnpackFailed',
            'evbMove:',
            'evbMoved:',
            '!insertmacro evbAwaitPackage',
        ]);
        for (const macro of Object.values(macros)) {
            assert.doesNotMatch(macro, /evbFlushFile "\$INSTDIR\\\$\{APP_EXECUTABLE_FILENAME\}"/u);
        }
        inOrder(macros.customAfterReplace, [
            'evbFlushFile "$newStartMenuLink"',
            'evbFlushFile "$newDesktopLink"',
            // Only what comes after this counts.
            'StrCpy $evbFlushed "true"',
            'evbFlushFile "$INSTDIR\\${UNINSTALL_FILENAME}"',
            '!insertmacro evbEndSetup\n    ${endIf}\n',
            '!insertmacro evbAccept\n    !insertmacro evbGiveUp',
        ]);
        inOrder(macros.evbAccept, [
            'ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp',
            '${if} $R1 != ""',
            'evbRecord "${EVB_REPAIR_KEY}" OldApp "$R1"',
            '${if} $evbFlushed == "true"\n      DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Unsure',
            'NewApp\n      !insertmacro evbFlushRegistry',
        ]);
    }
});

/** A function that the header defines, by its name. */
function headerPart(macros, name) {
    return macros.customHeader.match(new RegExp(`Function ${name}\\n[\\s\\S]*?FunctionEnd`, 'u'))[0];
}

test('the record calls an app whole only after the proof, and until the next change', () => {
    for (const macros of setupMacros()) {
        // Each time is later than the other one, also if the clock was set back.
        inOrder(macros.evbTimeAfter, ['GetSystemTimeAsFileTime', 'Int64Op $R4 > $R3', 'Int64Op $R3 + 1\n      Pop $R4']);
        inOrder(macros.evbSayWhole, ['evbTimeAfter Since', 'WholeAt "$R4"', 'Whole "${FOLDER}"', 'evbFlushRegistry']);
        inOrder(macros.evbAccept, [
            'OldApp "$R1"',
            'NewApp\n      !insertmacro evbFlushRegistry',
            '${if} $evbFlushed == "true"\n    !insertmacro evbSayWhole',
        ]);
        inOrder(macros.customReplace, [
            '${if} $evbRepair == "false"',
            'Repair ""',
            '${if} $evbFlushed == "false"\n      Goto evbNotArmed',
            'evbRecord "${EVB_REPAIR_KEY}" Folder "$INSTDIR"',
            'OldApp "$R1"',
            'NewApp\n',
            // No repair belongs to the record until it is complete.
            '${if} $evbRepair == "false"',
            'OtherApp "$R1"',
            'HashFile} $R1 "SHA2-256" "$evbSetup"',
            'Digest "$R1"',
            'evbTimeAfter WholeAt',
            'Since "$R4"',
            'Repair "$R4-$evbToken"',
            'evbFlushRegistry',
        ]);
        inOrder(macros.evbForgetApp, ['Folder\n', 'NewApp\n', 'Since\n']);
        assert.doesNotMatch(macros.evbForgetRepair + macros.evbForgetApp, /Whole/u);
        const writers = Object.values(macros).filter((text) => text.includes('!insertmacro evbSayWhole'));
        assert.deepEqual(writers, [macros.evbAccept, macros.evbAnswerOtherScope]);
    }
});

test('a repair acts only for its own record, and only on versions that this record knows', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.customSectionStart, [
            'Call evbAwaitOthers',
            'Call evbAskRecord',
            '${if} $evbGate == "hand"\n      !insertmacro evbLeaveToPerson',
            // Nothing is written before that is decided.
            'Tries "$R4"',
            '!insertmacro evbProve "$R0"',
            'Call evbPutBack',
        ]);
        // The uninstaller takes the same lock, unless a setup that has it runs the uninstaller.
        inOrder(macros.evbCancelRepair, ['${ifNot} ${isUpdated}', 'Call un.evbAwaitOthers', 'evbAskToClose', 'evbForgetRepair']);
        inOrder(macros.evbLeaveToPerson, ['StrCpy $evbLast "true"', 'evbGiveUp', 'SetErrorLevel 2', 'Quit']);
        const gate = headerPart(macros, 'evbAskRecord');
        assert.doesNotMatch(gate, /WriteReg|DeleteReg|evbRecord|Rename|RMDir|Delete /u);
        inOrder(gate, [
            'StrCpy $evbGate "hand"',
            '${orIf} $R3 != "$R2-$evbToken"\n        Return',
            'HashFile} $R3 "SHA2-256" "$evbSetup"',
            '${orIf} $R2 != $R3\n        Return',
            'OtherApp',
            'Call evbHasStranger',
            'Call evbIdentify',
            'Call evbCheckPackage',
            '${if} $R3 == "old"\n      ${orIf} $R2 == "same"\n      ${orIf} $R4 == ""\n        ${if} $R3 != "unknown"\n          StrCpy $evbGate "go"',
        ]);
        // A version of which a part could not be read is never one that the record knows.
        inOrder(headerPart(macros, 'evbIdentify'), ['StrCpy $R0 "unknown"', '${elseif} $R1 != "unknown"', 'evbCompare NewApp new']);
        // Both are looked at again right before they move.
        inOrder(macros.customReplace, ['evbMove:', '${if} $R0 != $evbThere', 'Goto evbStop', 'Rename "$INSTDIR" "$evbGone"']);
        inOrder(macros.evbRemoveOther, [
            'OtherApp',
            '${elseif} $R1 != $R4',
            'Call evbReceipt',
            '${if} "$R4" != "$R5"',
            'SetErrors',
            'Rename "${FOLDER}" "$R0"',
        ]);
        // An unknown version that an ordinary setup finds is the way back, and proves nothing.
        inOrder(macros.customReplace, ['${elseif} $R4 == "unknown"', 'Unsure "1"', 'OldApp "$R1"']);
        inOrder(macros.evbProve, ['" OldApp\n', 'Unsure\n', '${if} $R3 == ""\n        StrCpy $evbProven "true"']);
    }
});

test('an earlier repair cannot find the record of a new setup', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.customReplace, [
            '!insertmacro evbRetireOther',
            'evbTakeEntry "${EVB_REPAIR_ENTRY}"',
            'evbTakeEntry "${EVB_AGAIN_ENTRY}"',
            '!insertmacro evbFlushRegistry',
            'evbRecord "${EVB_REPAIR_KEY}" Folder "$INSTDIR"',
            'evbArm SHELL_CONTEXT "" "${EVB_REPAIR_ENTRY}"',
            'DeleteRegValue SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_AGAIN_ENTRY}"',
            'Rename "$INSTDIR" "$evbGone"',
        ]);
        inOrder(macros.evbTakeEntry, ['${if} $R1 != ""', 'evbArm']);
        inOrder(macros.evbRetireOther, ['Call evbSameFolder', 'evbDropEntries HKU', 'evbArm HKU', 'evbFlushKey 0x80000003']);
        // Without someone to notify, even an earlier setup's folders must stay untouched.
        inOrder(macros.customSectionStart, [
            '${if} $installMode == "all"\n    Call evbPersonSid',
            'RegOpenKeyEx(p 0x80000003, t "$evbPerson"',
            '${if} $evbPerson == ""',
            'SetErrorLevel ${EVB_NOT_LOGGED_ON}\n      Quit',
            'Call evbAskRecord',
            'ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder',
            'Call evbPutBack',
            '!insertmacro evbClearFolders',
        ]);
        inOrder(macros.evbDropEntries, ['DeleteRegValue', 'ReadRegStr', '${if} "$R3$R4" != ""', 'StrCpy $evbFlushed "false"']);
    }
});

test('a proven folder settles the record of the other scope for it', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.customAfterReplace, [
            '${andIf} $evbProven == "true"\n',
            // A cut between the two leaves the proof.
            '!insertmacro evbAnswerOtherScope\n    !insertmacro evbForgetOtherScope',
            '"--evb-user',
            '${if} $evbFlushed == "true"\n      !insertmacro evbForgetRepair',
        ]);
        const [all, user] = macros.evbForgetOtherScope.split('\n  ${else}\n');
        inOrder(all, [
            'ReadRegStr $R0 HKU "$evbPerson',
            'Call evbSameFolder',
            '${if} $R2 == "true"',
            'evbDropEntries HKU',
            'evbForgetApp HKU',
        ]);
        // With the rights of an administrator no folder is taken from the record of a user.
        assert.doesNotMatch(all, /evbClearFolders|evbForgetRepair|SetShellVarContext|EVB_FOLDERS_KEY/u);
        inOrder(user, [
            'ReadRegStr $R0 HKLM',
            'Call evbSameFolder',
            '${if} $R2 == "true"',
            // The question of an earlier test build is in the hive of the user.
            'DeleteRegValue HKCU "${EVB_RUN_ONCE}" "${EVB_ASK_ENTRY}"',
            'ClearErrors\n      WriteRegStr HKLM "${EVB_REPAIR_KEY}" Folder "$R0"\n      ${ifNot} ${errors}',
            'SetShellVarContext all\n        StrCpy $installMode "all"',
            '!insertmacro evbForgetRepair',
            'HKLM "${EVB_REPAIR_KEY}" User',
            '!insertmacro evbFlushRegistry',
            'StrCpy $installMode "CurrentUser"\n        SetShellVarContext current',
        ]);
        inOrder(macros.evbAnswerOtherScope, [
            // A repair of 0.2.0 asks only for this.
            '${if} $installMode == "all"\n    !insertmacro evbSayWhole "$INSTDIR"',
            'ReadRegStr $R0 HKLM',
            'Call evbSameFolder',
            'evbSayWhole "$R0"',
        ]);
    }
});

test('two names that lead nowhere are not the same folder', () => {
    for (const macros of setupMacros()) {
        inOrder(headerPart(macros, 'evbSameFolder'), [
            '${if} $R0 != ""\n      ${andIf} $R0 == $R1',
            'Call evbRealPath',
            '${if} $R0 != ""\n        ${andIf} $R0 == $R1',
        ]);
    }
});

test('setup tells the app how to retry an update', () => {
    const script = readFileSync(new URL('../../build/installer.nsh', import.meta.url), 'utf8');
    assert.match(script, /^!define EVB_IN_USE 32$/mu);
    assert.match(script, /^!define EVB_DISK_FULL 112$/mu);
    assert.match(script, /^!define EVB_NOT_LOGGED_ON 1245$/mu);
    for (const macros of setupMacros()) {
        assert.equal(
            macros.customCheckAppRunning.match(/SetErrorLevel \$\{EVB_IN_USE\}\n(?:\s+!insertmacro evbSayNotUpdated\n)?\s+Abort/gu).length,
            2,
        );
        inOrder(macros.customReplace, [
            'StrCpy $evbExit 2\n',
            'IDRETRY evbMove\n  StrCpy $evbExit ${EVB_IN_USE}\n  Goto evbStop',
            'evbUnpackFailed:',
            'GetDiskFreeSpaceEx',
            'StrCpy $evbExit ${EVB_DISK_FULL}',
            'evbDamaged:',
            'evbStop:',
            '!insertmacro evbEndSetup',
        ]);
    }
});

test('where the first repair command has room, the second has too', () => {
    const script = readFileSync(new URL('../../build/installer.nsh', import.meta.url), 'utf8');
    const define = (name) => script.match(new RegExp(`^!define ${name} "(.+)"$`, 'mu'))[1];
    const [first, second] = ['EVB_REPAIR_ARGUMENTS', 'EVB_AGAIN_ARGUMENTS'].map(define);
    assert.notEqual(first, second);
    assert.equal(first.length, second.length);
    // The longest path of a setup without a short name. The Windows test uses it too.
    const command = `"" ${first.replace('$evbToken', '0'.repeat(16))} /currentuser`;
    assert.equal(259 - command.length, 201);
    // The app asks for the same command before it closes.
    const app = readFileSync(new URL('../updater/src/windows.rs', import.meta.url), 'utf8');
    assert.ok(app.includes(`"\\"{}\\" ${first.replace('$evbToken', '{}')} /currentuser"`));
    assert.match(app, /const REPAIR_TOKEN: usize = 16;/u);
    for (const { evbArm } of setupMacros()) {
        inOrder(evbArm, ['${if} $R3 >= 260', '/SHORT', '${if} $R3 < 260\n  ${andIf} $R4 != "\\\\?\\"\n    WriteRegStr']);
    }
});

// At a sign-in Windows uses up an entry with such a path and starts nothing.
test('setup takes the prefix of the launcher off its own path before it does anything else', () => {
    for (const macros of setupMacros()) {
        const { evbArm, evbPlainPath, preInit } = macros;
        assert.match(preInit, /^\s*!ifndef BUILD_UNINSTALLER\n\s*!insertmacro evbPlainPath\n/u);
        inOrder(evbPlainPath, [
            // NSIS does not let a script change $EXEPATH.
            'StrCpy $evbSetup $EXEPATH\n',
            '${if} $R0 == "\\\\?\\"',
            '${if} $R0 >= 264\n      GetFullPathName /SHORT $R1 $R1',
            '${if} $R0 == "\\\\?\\UNC\\"',
            'StrCpy $R1 $R1 "" 8',
            'StrCpy $R1 "\\\\$R1"',
            // Only a drive: a volume without a letter has no plain name.
            '${elseif} $R2 == ":\\"',
            'StrCpy $R1 $R1 "" 4',
            'Push $evbSetup\n    Call evbRealPath',
            'Push $R1\n    Call evbRealPath',
            '${if} $R0 != ""\n    ${andIf} $R0 == $R2',
            'StrCpy $evbSetup $R1',
        ]);
        // Everything else uses the plain path.
        assert.equal(
            Object.values(macros)
                .join('\n')
                .match(/\$EXEPATH/gu).length,
            1,
        );
        // Setup then says that it could not prepare a repair, and changes nothing.
        inOrder(evbArm, [
            'StrCpy $R4 $evbSetup 4',
            '${andIf} $R4 != "\\\\?\\"\n    WriteRegStr',
            '${orIf} $R4 == "\\\\?\\"\n    StrCpy $evbFlushed "false"',
        ]);
    }
});

test('setup ends only an MCP proxy of its own app, and only when nothing else runs', () => {
    const languages = setupLanguages();
    // The two starts that the app itself takes for a proxy.
    const proxy = readFileSync(new URL('../updater/src/mcp_proxy.rs', import.meta.url), 'utf8');
    const native = proxy.match(/NATIVE_ARG: &str = "([^"]+)"/u)[1];
    const legacy = `\\${proxy.match(/LEGACY_SCRIPT: &str = "([^"]+)"/u)[1].replaceAll('/', '\\')}`;
    for (const macros of setupMacros()) {
        const running = macros.evbClearFunctions.match(/Function \$\{UN\}evbIsRunning[\s\S]*?FunctionEnd/u)[0];
        // A failed look at the processes means open, also for the folders asked about.
        const open = (indent) => `\n${indent}!if "\${UN}" == ""\n${indent}  StrCpy $evbHere "true"\n${indent}!endif\n`;
        inOrder(running, [
            '${nsProcess::FindProcess}',
            `\${if} $1 != 603\n          StrCpy $7 "true"${open(' '.repeat(10))}`,
            `\${if} $9 = 0\n        StrCpy $7 "true"${open(' '.repeat(8))}`,
        ]);
        inOrder(running, [
            'OpenProcess(i 0x101001, i 0, i r3) p .r5',
            'QueryFullProcessImageNameW(p r5',
            '${if} $6 == "$INSTDIR\\${APP_EXECUTABLE_FILENAME}"',
            'NtQueryInformationProcess(p r5, i 60',
            '${if} $4 = 2\n',
            `\${if} $6 S== "${native}"`,
            `\${if} $6 == "${legacy}"`,
            // Anything else is the app, and then nothing is ended.
            'Push $5\n          ${else}\n            StrCpy $7 "true"',
            '${if} $7 == "false"',
            'TerminateProcess(p r5, i 0)',
            // It never looks for ever.
            '${if} $0 >= 6\n        ${ExitDo}',
            // Windows starts no program that is open without sharing. It is let go last.
            'CreateFile(t "$evbProxy", i 0x80000000, i 0,',
            '${andIf} $0 >= 3\n      StrCpy $7 "proxy"',
            'CloseHandle(p $evbHold)',
        ]);
        assert.equal(running.split('TerminateProcess').length, 2);
        // Only an uninstaller stops for a proxy that starts again and again.
        inOrder(macros.customCheckAppRunning, ['BUILD_UNINSTALLER\n', '${if} $R0 == "proxy"', '!endif', '${if} $R0 == "true"\n']);
        inOrder(macros.evbRemoveOther, ['Call evbIsRunning', 'Rename "${FOLDER}" "$R0"', '${if} $R1 != "proxy"', '${orIf} $R3 >= 15']);
        // No other place looks for the name alone.
        const others = Object.values(macros).join('\n').split('nsProcess::FindProcess').length;
        assert.equal(others, 2);
        // Opened again while setup unpacked: nothing moves, and setup asks as for a held file.
        inOrder(macros.customReplace, [
            'evbMove:',
            'Call evbIsRunning\n  Pop $R0\n  ${if} $R0 == "true"\n    Goto evbHeld',
            'Rename "$INSTDIR" "$evbGone"',
            'evbHeld:',
            '${if} $R1 < 15',
            'IDRETRY evbMove\n  StrCpy $evbExit ${EVB_IN_USE}',
        ]);
        inOrder(macros.evbRemoveOther, [
            'Call evbIsRunning\n        Pop $R1',
            '${if} $R1 == "true"\n          StrCpy $evbHidden "open"\n          SetErrors\n          ${ExitDo}\n        ${endIf}\n',
            'Rename "${FOLDER}" "$R0"',
            '${ifNot} ${errors}',
        ]);
        inOrder(macros.customAfterReplace, [
            '!insertmacro evbForgetRepair',
            '${andIf} $evbHidden == "open"',
            'evbRecord "${EVB_REPAIR_KEY}" Other "$evbOldFolder"',
        ]);
        for (const name of ['evbElsewhere', 'evbNotUpdated']) {
            const texts = [...macros[`${name}Texts`].matchAll(/LangString (\w+) \$\{LANG_(\w+)\} "([^"]+)"/gu)];
            assert.ok(texts.every(([, id]) => id === name));
            assert.deepEqual(texts.map(([, , language]) => language).sort(), [...languages].sort());
            assert.equal(new Set(texts.map(([, , , text]) => text)).size, texts.length);
            assert.ok(texts.every(([, , , text]) => text.includes('${PRODUCT_NAME}')));
        }
        // The question has no sentence in a fixed language, and an update that gives up
        // says why on its page.
        inOrder(macros.customCheckAppRunning, [
            '!insertmacro evbSayNotUpdated\n          Abort',
            'MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION',
            '"$(appCannotBeClosed)$\\r$\\n$\\r$\\n$(evbElsewhere)" IDRETRY evb_check_app_running',
        ]);
        inOrder(macros.evbSayNotUpdated, [
            '${ifNot} ${Silent}',
            'IntOp $R2 $R2 & 0xFFFFFFE0',
            'SetWindowLong(p R1, i -16, i R2)',
            'WM_SETTEXT',
            '$(evbNotUpdated)',
            '$(evbElsewhere)',
        ]);
    }
});

test('every function of setup gives its caller the registers back', () => {
    // The lines at the start and at the end of a function that only move values.
    const moves = (lines) =>
        lines.slice(
            0,
            lines.findIndex((line) => !/^(?:Push|Pop|Exch)\b/u.test(line)),
        );
    const restores = (body) => {
        const lines = body.split('\n').filter((line) => /^\S/u.test(line) && !line.startsWith(';'));
        const registers = {};
        const stack = Array.from({ length: 9 }, (_, index) => `argument ${index}`);
        const run = (part) => {
            for (const [move, name] of part.map((line) => line.split(' '))) {
                if (name) {
                    registers[name] ??= name;
                }
                const top = stack.length - 1;
                if (move === 'Push') {
                    stack.push(registers[name] ?? name);
                } else if (move === 'Pop') {
                    registers[name] = stack.pop();
                } else if (!name) {
                    [stack[top], stack[top - 1]] = [stack[top - 1], stack[top]];
                } else if (/^\d$/u.test(name)) {
                    [stack[top], stack[top - name]] = [stack[top - name], stack[top]];
                } else {
                    [stack[top], registers[name]] = [registers[name], stack[top]];
                }
            }
        };
        run(moves(lines));
        for (const name of Object.keys(registers)) {
            registers[name] = 'changed';
        }
        run(moves(lines.toReversed()).toReversed());
        return Object.entries(registers).every(([name, value]) => !name.startsWith('$') || value === name || value === 'changed');
    };
    // Two arguments, one result: the wrong and the right end.
    const start = 'Exch $R1\nExch\nExch $R0\nPush $R2\nStrCpy $R0 "x"\nPop $R2\n';
    assert.equal(restores(`${start}Pop $R1\nExch $R0`), false);
    assert.equal(restores(`${start}Exch $R0\nExch\nPop $R1`), true);
    const script = readFileSync(new URL('../../build/installer.nsh', import.meta.url), 'utf8');
    const functions = [...script.matchAll(/^( *)Function (\S+)\n([\s\S]*?)^\1FunctionEnd/gmu)];
    assert.ok(functions.length > 15);
    for (const [, indent, name, body] of functions) {
        assert.ok(restores(body.replaceAll(new RegExp(`^${indent}  `, 'gmu'), '')), name);
    }
});

test('a repair without a next one says so in a window, in every setup language', () => {
    const languages = setupLanguages();
    for (const macros of setupMacros()) {
        const texts = [...macros.evbUnfinishedTexts.matchAll(/LangString evbUnfinished \$\{LANG_(\w+)\} "([^"]+)"/gu)];
        assert.deepEqual(texts.map(([, language]) => language).sort(), [...languages].sort());
        assert.equal(new Set(texts.map(([, , text]) => text)).size, texts.length);
        assert.ok(texts.every(([, , text]) => text.includes('${PRODUCT_NAME}')));
        // With /SD a silent setup would not show it. Whoever waits for a setup that is not
        // a repair gets its answer at once: the notice has its own process.
        inOrder(macros.evbShowUnfinished, ['MessageBox', '$(evbUnfinished)', '$evbSetup']);
        assert.doesNotMatch(macros.evbShowUnfinished, /\/SD/u);
        inOrder(macros.evbGiveUp, [
            '${if} $evbLast == "true"\n      !insertmacro evbShowUnfinished',
            '${elseif} $evbRepair == "false"\n    ${andIf} $evbProven == "false"\n    ${andIf} ${Silent}',
            'ExecShellAsUser} $R0 "$evbSetup" "open" "--evb-unfinished"',
        ]);
        inOrder(macros.preInit, ['"--evb-unfinished"', 'evbShowUnfinished', 'quitSuccess', '"--evb-user"']);
        // Every end that keeps the record.
        inOrder(macros.customCheckAppRunning, ['evb_update_app_still_running:', 'evbGiveUp', 'Abort']);
        inOrder(macros.customAfterReplace, ['evbForgetRepair\n', '\n  ${else}\n', '    !insertmacro evbGiveUp']);
    }
});

test('a repair restores a moved folder, and a removal leaves none', () => {
    for (const macros of setupMacros()) {
        inOrder(macros.customSectionStart, [
            'Rename "$R1" "$R0"',
            '!insertmacro evbProve "$R0"',
            '${if} $evbProven == "true"\n    evbClearAgain:\n    !insertmacro evbClearFolders',
        ]);
        assert.match(macros.customUnInstall, /!insertmacro evbCancelRepair\n/u);
        inOrder(macros.customAfterReplace, [
            'evbFlushFile "$INSTDIR\\${UNINSTALL_FILENAME}"',
            'evbFlushKey 0x80000001 "${UNINSTALL_REGISTRY_KEY}"',
            '!insertmacro evbFlushRegistry',
            '!insertmacro evbAwaitPackage',
            '!insertmacro evbProve "$INSTDIR"',
            '${if} $evbFlushed == "true"\n  ${andIf} $evbProven == "true"',
            '!insertmacro evbForgetRepair',
        ]);
    }
});

// "type source output" takes the output without a dot. A dot after a source, with
// or without a space, makes the System plugin drop the result without an error.
const droppedOutputs = (script) =>
    [...script.matchAll(/^\s*System::Call (['"`])(.*)\1/gmu)]
        .flatMap(([, , call]) => call.slice(call.indexOf('(') + 1).split(/[,()]/u))
        .filter((value) => /^\s*(?:&[a-z]\d+(?!\d)|\*?[a-z@])\s*[^\s.].*\./iu.test(value.replace(/"[^"]*"/gu, 'text')));

test('setup reads every result of a Windows call', () => {
    for (const broken of ['*p 0 .R3', '*p 0.R3', 'i R1 .R2', 't "a" .R2']) {
        assert.equal(droppedOutputs(`System::Call 'a::B(i 0, ${broken}) i .R0'`).length, 1, broken);
    }
    for (const sound of ['*p .R3', '*p.R3', '*p 0 R3', 't "a.b"', 'i 0x20119', '&i2 .R5', '&w260 .R5']) {
        assert.deepEqual(droppedOutputs(`System::Call 'a::B(i 0, ${sound}) i .R0'`), [], sound);
    }
    for (const file of ['../../build/installer.nsh', './windows/stable.nsh']) {
        assert.deepEqual(droppedOutputs(readFileSync(new URL(file, import.meta.url), 'utf8')), []);
    }
    for (const { evbFlushKey } of setupMacros()) {
        inOrder(evbFlushKey, ['RegOpenKeyEx', '*p .R3) i .R4', 'RegFlushKey(p R3) i .R4', '${if} $R4 != 0', '"false"']);
    }
});

test('Stable and Next DMG layouts keep a 600x450 window over full-bleed artwork at both display scales', async () => {
    for (const artwork of [
        fileURLToPath(new URL('../../resources/', import.meta.url)),
        fileURLToPath(new URL('../assets/next/', import.meta.url)),
    ]) {
        const dmg = macDmgOptions(shipping, artwork);
        assert.deepEqual(dmg.contents, shipping.dmg.contents);
        assert.equal(dmg.iconSize, shipping.dmg.iconSize);
        assert.deepEqual(dmg.window, { width: 600, height: 450 });
        assert.equal(dmg.writeUpdateInfo, false);
        assert.equal(dmg.background, path.join(artwork, 'dmg-background.png'));
        for (const scale of [1, 2]) {
            const image = await loadImage(scale === 1 ? dmg.background : dmg.background.replace(/\.png$/u, '@2x.png'));
            assert.deepEqual([image.width, image.height], [1800 * scale, 1200 * scale]);
        }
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

test('Store validation and Nightly versions cannot cross lanes', () => {
    const hosted = {
        ...env,
        RUNNER_OS: 'Windows',
    };
    const win = (patch) => nightly('win32', 'x64', patch);
    assert.throws(() => win({ identity: 'rehearsal', version: '0.0.1-nightly.20261220.2' }));
    assert.throws(() => win({ version: '0.0.1-nightly.20261220.2' }));
    assert.throws(() => win({ version: '0.0.1-nightly.20260231.1' }));
    assert.throws(() => win({ identity: 'next', developmentVersion: '0.1.0' }));
    assert.throws(() => win({ env: {} }));
    assert.throws(() => win({ env: { ...hosted, RUNNER_OS: 'macOS' } }));
    assert.throws(() => requireSigningRunner(hosted, 'Windows', 'rehearsal', version));
    for (const patch of [
        { EVB_RELEASE_DESKTOP: 'electron' },
        { EVB_RELEASE_DESKTOP: 'rehearsal' },
        { EVB_RELEASE_VERSION: '0.0.1-nightly.20261220.2' },
        { EVB_RELEASE_DRY_RUN: 'true' },
        { GITHUB_SHA: '4'.repeat(40) },
        { EVB_RELEASE_CHANNEL: 'stable' },
    ]) {
        assert.throws(() => win({ env: { ...hosted, ...patch } }));
    }
    assert.throws(() => win({ identity: 'store' }));
    const store = win({ identity: 'store', version: '0.1.631' });
    assert.equal(store.expected.distribution, 'store');
    assert.equal(store.helper, undefined);
    assert.equal(updateMetadata(store, ''), undefined);
    assert.throws(() => nightly('darwin', 'x64'));
    assert.throws(() => nightly('linux', 'ia32'));
    assert.throws(() => nightly('darwin', 'arm64', { env: {} }));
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
        assert.equal(nightly(platform, arch).buildsAssociations, buildsAssociations);
    }
    const setup = readFileSync(new URL('./windows/stable.nsh', import.meta.url), 'utf8');
    assert.deepEqual(
        [...setup.matchAll(/^ {2}!insertmacro evbCapability (\w+)$/gmu)].map(([, ext]) => ext),
        extensions,
    );
    assert.match(setup, /\$\{if\} \$R0 < 17134/u);
    // The Explorer command keeps the Electron setup's key, so an update replaces it.
    const electron = readFileSync(new URL('../../build/installer.nsh', import.meta.url), 'utf8');
    assert.equal(electron.match(/^!define EVB_COMBINE_KEY /gmu).length, 1);
    assert.doesNotMatch(setup, /!define EVB_COMBINE_KEY/u);
    assert.ok(electron.includes('WriteRegStr HKCU "${EVB_COMBINE_KEY}" ""'));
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
        EVB_RELEASE_DRY_RUN: 'true',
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
        { EVB_RELEASE_DESKTOP: 'rehearsal' },
        { EVB_RELEASE_VERSION: '0.1.639' },
        { EVB_RELEASE_TARGET_SHA: 'main' },
        { GITHUB_REF: 'refs/heads/topic' },
    ]) {
        assert.throws(() => stable({ env: { ...hosted, ...patch } }));
    }
    assert.throws(() => stable({ version }));
    assert.throws(() => stable({ version, unsigned: true }));
    assert.throws(() => requireSigningRunner(hosted, 'Windows', 'nightly', '0.1.638-nightly.20261225.1'));
    assert.throws(() => nightly('win32', 'x64', { unsigned: true }));
});

test('compiled identity is checked independently for viewer and helper', () => {
    for (const [platform, arch] of targets) {
        const plan = nightly(platform, arch);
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
        [nightly('linux', 'x64'), 'com.evb.viewer', '/opt/EVB Viewer/evb-update-helper'],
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
        // A coreutils program may be one for all of them, which ends under another name.
        copyFileSync('/bin/sh', program);
        const run = (...args) => {
            const script = preinst({ ...plan, installRoot });
            const { status, stderr } = spawnSync('/bin/sh', ['-c', script, 'preinst', ...args], { encoding: 'utf8' });
            return [status, stderr];
        };
        const open = async (file) => {
            const app = spawn(file, ['-c', 'read line']);
            t.after(() => app.kill());
            await once(app, 'spawn');
            return app;
        };

        writeFileSync(marker, '');
        await open('/bin/sh');
        assert.deepEqual(run('upgrade', '0.1.637'), [0, ''], 'closed');
        const app = await open(program);
        const [status, message] = run('upgrade', '0.1.637');
        assert.equal(status, 1);
        assert.match(message, /^EVB Viewer is open\. Save your work, close EVB Viewer, then install this package again\./u);
        assert.match(message, /If no window is open, an AI assistant .* still uses EVB Viewer: close the assistant first\./u);
        assert.equal(app.exitCode, null, 'the open app is left alone');
        assert.deepEqual(run('install'), [0, ''], 'a first install');
        rmSync(marker);
        assert.deepEqual(run('upgrade', '0.1.638'), [0, ''], 'native over native');
    },
);

test('the deb removes its alternative in prerm before files vanish, and not in postrm', { skip: process.platform === 'win32' }, (t) => {
    const dir = scratch(t);
    const bin = path.join(dir, 'bin');
    const log = path.join(dir, 'calls.log');
    mkdirSync(bin);
    writeFileSync(path.join(bin, 'update-alternatives'), `#!/bin/sh\nprintf '%s\\n' "$*" >> '${log}'\n`, { mode: 0o755 });
    const plan = packagePlan({ identity: 'stable', unsigned: true, platform: 'linux', arch: 'x64', version: '0.1.638', env: {} });
    const script = prerm(plan);
    const env = { ...process.env, PATH: `${bin}:${process.env.PATH ?? ''}` };
    for (const phase of ['upgrade', 'remove', 'deconfigure']) {
        const { status, stderr } = spawnSync('/bin/sh', ['-c', script, 'prerm', phase], { encoding: 'utf8', env });
        assert.equal(status, 0, stderr);
    }
    assert.deepEqual(readFileSync(log, 'utf8').trim().split('\n'), [
        '--remove evb-viewer /opt/EVB Viewer/evb-viewer',
        '--remove evb-viewer /opt/EVB Viewer/evb-viewer',
    ]);
    assert.doesNotMatch(readFileSync(new URL('./deb/postrm.tpl', import.meta.url), 'utf8'), /update-alternatives/u);
});

test('each native Nightly feed describes the actual bytes and one architecture', (t) => {
    const dir = scratch(t);
    const names = new Set();
    for (const [platform, arch] of targets) {
        const plan = nightly(platform, arch);
        if (platform === 'linux') {
            assert.equal(updateMetadata(plan, dir), undefined);
            continue;
        }
        const name = 'EVB-Viewer-' + version + '-' + arch + (platform === 'darwin' ? '.zip' : '-setup.exe');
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
    }
    assert.deepEqual(names, new Set(['native-nightly-mac.yml', 'native-nightly-win-x64.yml', 'native-nightly-win-arm64.yml']));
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

test('the updater knows the registry keys the Windows setups derive from their app ids', () => {
    // electron-builder: a version 5 UUID of the app id in its own namespace.
    const namespace = Buffer.from('50e065bc313411e69bab38c9862bdaf3', 'hex');
    const source = readFileSync(new URL('../updater/src/identity.rs', import.meta.url), 'utf8');
    for (const [names, appId] of [
        ['Self::Stable | Self::Store', shipping.appId],
        ['Self::Development | Self::Next', packagePlan({ platform: 'win32', arch: 'x64', developmentVersion: '0.1.0', env }).appId],
    ]) {
        const digest = createHash('sha1').update(namespace).update(appId).digest().subarray(0, 16);
        digest[6] = (digest[6] & 0x0f) | 0x50;
        digest[8] = (digest[8] & 0x3f) | 0x80;
        const key = digest.toString('hex').replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5');
        assert.ok(source.includes(`${names} => "${key}",`), `${names} must be ${key}`);
    }
});

test('signing requires a protected hosted release, with the exact enrolled identity', () => {
    requireSigningRunner(env, 'macOS', 'native-nightly', version);
    assert.throws(() => requireSigningRunner({ ...env, EVB_RELEASE_TARGET_SHA: '4'.repeat(40) }, 'macOS', 'native-nightly', version));
    assert.throws(() => requireSigningRunner({ ...env, GITHUB_SHA: 'x', EVB_RELEASE_TARGET_SHA: 'x' }, 'macOS', 'native-nightly', version));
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
        'EVB_RELEASE_DESKTOP',
    ]) {
        assert.throws(() => requireSigningRunner({ ...env, [key]: '' }, 'macOS', 'native-nightly', version));
    }
    const thumbprint = 'A'.repeat(40);
    const line = '1) ' + thumbprint + ' "Developer ID Application: Test (' + team + ')"';
    assert.equal(selectDeveloperId(line, team), thumbprint);
    assert.throws(() => selectDeveloperId(line, 'ZZZZZ00000'));
    assert.throws(() => selectDeveloperId(line + '\n' + line, team));
    assert.throws(() => selectDeveloperId(line.replace('Application', 'Installer'), team));
    const win = nightly('win32', 'x64');
    const enrolled = nightly('win32', 'x64', { env: { ...env, RUNNER_OS: 'Windows', EVB_WINDOWS_UPDATER_PUBLISHER: 'Example' } });
    const credentials = { ...env, RUNNER_OS: 'Windows', WIN_CSC_LINK: 'test', WIN_CSC_KEY_PASSWORD: 'test' };
    assert.equal(windowsSigning(win, {}), false);
    assert.equal(windowsSigning(enrolled, credentials), true);
    assert.throws(() => windowsSigning(enrolled, {}));
    assert.throws(() => windowsSigning(win, credentials));
    assert.throws(() => windowsSigning(enrolled, { ...credentials, WIN_CSC_KEY_PASSWORD: '' }));
    assert.throws(() => windowsSigning(win, { CSC_LINK: 'unexpected' }));
});
