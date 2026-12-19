#!/usr/bin/env node
// Disposable installer for evb-viewer-next under the development identity of
// D12, by the D18 route: electron-builder --prepackaged over a native app
// directory (docs/gpui-migration.md, M09). It builds the installer shapes the
// shipping app uses, NSIS per user on Windows, DMG and update ZIP on macOS and
// deb on Linux, with no file associations, update feed or signing identity.
//
// Usage: node desktop/scripts/package.mjs --bin DIR --out DIR
// DIR holds the release binaries for this host: evb-viewer-next and evb-engine;
// on Windows also evb-windows-job-launcher.exe and vcruntime140.dll, and on
// macOS pdf-print-dialog. Run it on the system the installer is for.
import { execFileSync } from 'node:child_process';
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const root = path.dirname(desktop);
const { Arch, Platform, build } = createRequire(path.join(root, 'package.json'))('electron-builder');

/** @param {string} flag */
function option(flag) {
    const index = process.argv.indexOf(flag);
    const value = index === -1 ? undefined : process.argv[index + 1];
    if (!value) {
        throw new Error(`usage: package.mjs --bin DIR --out DIR (missing ${flag})`);
    }
    return path.resolve(value);
}

const bin = option('--bin');
const out = option('--out');
const version = /^version = "(.+)"$/mu.exec(readFileSync(path.join(desktop, 'Cargo.toml'), 'utf8'))?.[1];
const productName = 'EVB Viewer Next';
const executableName = 'evb-viewer-next';
const files = {
    darwin: ['evb-viewer-next', 'evb-engine', 'pdf-print-dialog'],
    linux: ['evb-viewer-next', 'evb-engine'],
    win32: ['evb-viewer-next.exe', 'evb-engine.exe', 'evb-windows-job-launcher.exe', 'vcruntime140.dll'],
}[process.platform];
if (!files || !version) {
    throw new Error(`Unsupported platform ${process.platform} or no version in desktop/Cargo.toml`);
}

// electron-builder reads the package identity from a project directory, so
// the installer gets its own, apart from the Electron app's package.json.
const stage = path.join(out, 'stage');
rmSync(out, { recursive: true, force: true });
mkdirSync(stage, { recursive: true });
writeFileSync(
    path.join(stage, 'package.json'),
    JSON.stringify({
        name: executableName,
        productName,
        version,
        description: productName,
        author: 'Eugene Barsky',
        homepage: 'https://github.com/evb0110/evb-viewer',
        license: 'MIT',
    }),
);
for (const icon of ['icon.icns', 'icon.ico', 'icon.png']) {
    copyFileSync(path.join(root, 'resources', icon), path.join(stage, icon));
}

/** The app directory electron-builder packages as is. */
let prepackaged;
if (process.platform === 'darwin') {
    prepackaged = path.join(stage, `${productName}.app`);
    const contents = path.join(prepackaged, 'Contents');
    mkdirSync(path.join(contents, 'MacOS'), { recursive: true });
    mkdirSync(path.join(contents, 'Resources'));
    copyFileSync(path.join(stage, 'icon.icns'), path.join(contents, 'Resources', 'icon.icns'));
    // LSUIElement stays unset: GPUI makes a windowed app a regular one (section 17, M02).
    writeFileSync(
        path.join(contents, 'Info.plist'),
        `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDisplayName</key><string>${productName}</string>
<key>CFBundleExecutable</key><string>${executableName}</string>
<key>CFBundleIconFile</key><string>icon.icns</string>
<key>CFBundleIdentifier</key><string>com.evb.viewer.next</string>
<key>CFBundleName</key><string>${productName}</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>${version}</string>
<key>CFBundleVersion</key><string>${version}</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
`,
    );
    for (const file of files) {
        cpSync(path.join(bin, file), path.join(contents, 'MacOS', file));
    }
    // Ad hoc: a sealed bundle without a signing identity (no notarization, M26).
    execFileSync('codesign', ['--force', '--deep', '--sign', '-', prepackaged], { stdio: 'inherit' });
} else {
    prepackaged = path.join(stage, 'app');
    // The deb target always writes its AppArmor profile (/etc/apparmor.d/<executable>,
    // scoped to this install path) into resources/, as in an Electron app directory.
    mkdirSync(path.join(prepackaged, 'resources'), { recursive: true });
    for (const file of files) {
        cpSync(path.join(bin, file), path.join(prepackaged, file));
    }
}

/** The newest glibc symbol version the Linux binaries need, for the deb's libc6 floor. */
function glibcFloor() {
    const versions = execFileSync('objdump', ['-T', ...files.map((file) => path.join(bin, file))], { encoding: 'utf8' })
        .match(/GLIBC_[0-9.]+/gu)
        ?.map((tag) => tag.slice('GLIBC_'.length).split('.').map(Number));
    const newest = versions?.sort((a, b) => a[0] - b[0] || (a[1] ?? 0) - (b[1] ?? 0)).at(-1);
    if (!newest) {
        throw new Error('No glibc symbol versions in the Linux binaries');
    }
    return newest.join('.');
}

const config = {
    appId: 'com.evb.viewer.next',
    productName,
    copyright: 'Copyright © 2026 Eugene Barsky',
    // Required by electron-builder's configuration; --prepackaged never reads Electron.
    electronVersion: '44.9.1',
    directories: { output: path.join(out, 'installers') },
    artifactName: 'EVB-Viewer-Next-${version}-${arch}.${ext}',
    publish: null,
    mac: { identity: null, icon: 'icon.icns', minimumSystemVersion: '14.0', target: ['dmg', 'zip'] },
    dmg: { format: 'ULFO', writeUpdateInfo: false },
    // The shipping per-user NSIS shape, without build/installer.nsh: its
    // Explorer Combine key belongs to the installed EVB Viewer (U0).
    // Per platform: on macOS electron-builder names the bundle after it, and
    // the bundle stays "EVB Viewer Next.app" with this executable inside.
    win: {
        artifactName: 'EVB-Viewer-Next-${version}-${arch}-setup.${ext}',
        executableName,
        icon: 'icon.ico',
        signAndEditExecutable: false,
        target: ['nsis'],
    },
    // No elevate.exe: it serves electron-updater's per-machine installs (M26).
    nsis: { oneClick: false, allowToChangeInstallationDirectory: true, perMachine: false, packElevateHelper: false },
    linux: {
        icon: 'icon.png',
        category: 'Office',
        executableName,
        maintainer: 'Eugene Barsky <34789976+evb0110@users.noreply.github.com>',
        vendor: 'Eugene Barsky',
        synopsis: 'PDF and DjVu document viewer (native preview)',
        target: ['deb'],
    },
    // What the binaries load: libxcb and xkbcommon linked, Wayland, Vulkan and
    // fonts opened at run time, the engine libc only. Not Electron's GTK set.
    deb:
        process.platform === 'linux'
            ? {
                  depends: [
                      `libc6 (>= ${glibcFloor()})`,
                      'libxcb1',
                      'libxkbcommon0',
                      'libxkbcommon-x11-0',
                      'libwayland-client0',
                      'libvulkan1',
                      'libfontconfig1',
                      'libfreetype6',
                  ],
                  recommends: ['mesa-vulkan-drivers'],
              }
            : undefined,
};

// As the shipping afterPack hook does: Nsis7z silently skips PE entries in
// BCJ2 streams, so the NSIS payload uses BCJ.
process.env.ELECTRON_BUILDER_7Z_FILTER = 'BCJ';
const platform = { darwin: Platform.MAC, linux: Platform.LINUX, win32: Platform.WINDOWS }[process.platform];
const arch = { arm64: Arch.arm64, x64: Arch.x64 }[process.arch];
const artifacts = await build({
    projectDir: stage,
    prepackaged,
    targets: platform.createTarget(null, arch),
    config,
});
for (const artifact of artifacts.filter((file) => existsSync(file) && !file.endsWith('.blockmap'))) {
    console.log(artifact);
}
