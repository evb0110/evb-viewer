#!/usr/bin/env node
// Build one installer set for the host. Next stays the default. Direct builds
// require an explicit identity and matching compile-time pins. Nothing here
// publishes, promotes a release, or modifies the input binaries.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, copyFileSync, existsSync, lstatSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { parse as parseYaml } from 'yaml';
import { linuxFloor, linuxMimeTypes, hostPackagePlan, reserveOutput, updateMetadata, verifyBuild } from './package-plan.mjs';
import { polkitPolicy } from './deb/polkit-policy.mjs';
import { preinst } from './deb/preinst.mjs';
import { prerm } from './deb/prerm.mjs';
import { macDmgOptions, prepareMacBundle, verifyMacPackages } from './package-macos.mjs';
import { checkWindowsPayload, prepareWindowsFiles, verifyWindowsInstaller } from './package-windows.mjs';

const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const root = path.dirname(desktop);
const require = createRequire(import.meta.url);
const { Arch, Platform, build } = require('electron-builder');
const builder = createRequire(createRequire(require.resolve('electron-builder')).resolve('app-builder-lib'));
const { values } = parseArgs({
    options: {
        bin: { type: 'string' },
        out: { type: 'string' },
        identity: { type: 'string' },
        version: { type: 'string' },
        unsigned: { type: 'boolean', default: false },
        'check-only': { type: 'boolean', default: false },
        'viewer-only': { type: 'boolean', default: false },
        'allow-debug': { type: 'boolean', default: false },
    },
});
if (!values.bin || !values.out) {
    throw new Error(
        'usage: package.mjs --bin DIR --out NEW_DIR [--identity next|native-nightly|stable|store --version V] [--unsigned] [--check-only [--viewer-only] [--allow-debug]]',
    );
}
const checkOnly = values['check-only'];
const viewerOnly = values['viewer-only'];
const allowDebug = values['allow-debug'];
if ((viewerOnly || allowDebug) && !checkOnly) {
    throw new Error('--viewer-only and --allow-debug require --check-only');
}
const bin = path.resolve(values.bin);
const out = path.resolve(values.out);
const plan = hostPackagePlan(values);
if (checkOnly && plan.identity !== 'next') {
    throw new Error('--check-only is only valid for unsigned next dry-runs');
}
const activePlan = viewerOnly
    ? {
          ...plan,
          files: plan.files.filter(([source]) => source === 'evb-viewer-next' + plan.extension),
      }
    : plan;
const { appId, productName, packageName, version, executable, prefix, identity } = plan;
const preview = identity === 'next';
const store = identity === 'store';
const stable = plan.expected.distribution === 'stable';
const mac = process.platform === 'darwin';
const windows = process.platform === 'win32';
const shipping = parseYaml(readFileSync(path.join(root, 'electron-builder.yml'), 'utf8'));
const stage = path.join(out, 'stage');
const installers = path.join(out, 'installers');
const prepackaged = path.join(stage, mac ? productName + '.app' : 'app');
const payload = mac ? path.join(prepackaged, 'Contents', 'MacOS') : prepackaged;
const resources = mac ? path.join(prepackaged, 'Contents', 'Resources') : path.join(prepackaged, 'resources');
const sha256 = (file) => createHash('sha256').update(readFileSync(file)).digest('hex');
const report = (file) => JSON.parse(execFileSync(file, ['--build-info'], { encoding: 'utf8', timeout: 15000, windowsHide: true }));
const readVersion = (file) => execFileSync(file, ['--version'], { encoding: 'utf8', timeout: 15000, windowsHide: true }).trim();

const diagnosticsFile = process.env.EVB_PACKAGE_DIAGNOSTICS_FILE || '';
const recordFailureDiagnostic = (error) => {
    if (!diagnosticsFile) {
        return;
    }
    try {
        const message = error instanceof Error ? error.message : String(error);
        writeFileSync(diagnosticsFile, `${message.slice(0, 4096)}\n`, 'utf8');
    } catch {
        // Best-effort diagnostics only.
    }
};

try {
    reserveOutput(out);
    mkdirSync(payload, { recursive: true });
    mkdirSync(resources, { recursive: true });
    writeFileSync(
        path.join(stage, 'package.json'),
        JSON.stringify({
            name: packageName,
            productName,
            version,
            description: shipping.linux.synopsis,
            author: 'Eugene Barsky',
            homepage: 'https://github.com/evb0110/evb-viewer',
            license: 'MIT',
        }),
    );
    const artwork = stable || store ? path.join(root, 'resources') : path.join(desktop, 'assets', 'next');
    for (const icon of ['icon.icns', 'icon.ico', 'icon.png']) {
        copyFileSync(path.join(artwork, icon), path.join(stage, icon));
    }
    for (const [source, destination] of activePlan.files) {
        const input = path.join(bin, source);
        const stat = lstatSync(input);
        if (!stat.isFile() || !stat.size) {
            throw new Error('Invalid native payload file ' + source);
        }
        copyFileSync(input, path.join(payload, destination));
    }
    const app = path.join(payload, executable + plan.extension);
    const verifiedMac = mac && plan.signed && process.env.EVB_MAC_VERIFIED_PARTS === 'true';
    const checkBinaries = () => {
        // The app builder and a clean runner checking both signed installers
        // own these executions. Never launch the candidate beside signing keys.
        if (verifiedMac) {
            return;
        }
        if (windows) {
            checkWindowsPayload(activePlan, payload);
        }
        verifyBuild(activePlan, 'evb-viewer-next', report(app), { allowDebug });
        if (readVersion(app) !== version) {
            throw new Error('The native viewer reports a different version');
        }
        if (activePlan.helper) {
            verifyBuild(activePlan, activePlan.helper, report(path.join(payload, activePlan.helper + plan.extension)), { allowDebug });
        }
    };
    if (!checkOnly) {
        checkBinaries();
    }

    const notices = path.join(resources, 'THIRD-PARTY-NOTICES.txt');
    if (verifiedMac) {
        copyFileSync(path.join(bin, 'THIRD-PARTY-NOTICES.txt'), notices);
    } else {
        const generator = path.join(desktop, 'scripts', 'notices.mjs');
        execFileSync(process.execPath, [generator, notices], { stdio: 'inherit' });
        execFileSync(process.execPath, [generator, '--check', notices], { stdio: 'inherit' });
    }
    if (mac) {
        prepareMacBundle({ plan: activePlan, bin, stage, prepackaged, resources, payload, shipping, builder });
    }
    if (checkOnly) {
        if (mac) {
            macDmgOptions(shipping, artwork);
        }
        if (process.platform === 'linux') {
            const versions = activePlan.files
                .map(([, name]) =>
                    execFileSync('readelf', ['--version-info', path.join(payload, name)], { encoding: 'utf8', maxBuffer: 16 << 20 }),
                )
                .join('\n');
            linuxFloor(versions, false);
        }
        checkBinaries();
        console.log(`Package dry-run checks passed (${activePlan.platform}-${activePlan.arch}${viewerOnly ? ', viewer-only' : ''}).`);
    } else {
        const platformPackagerFactory = windows ? await prepareWindowsFiles({ plan, builder, stage, payload, app }) : undefined;
        checkBinaries();

        const policy = process.platform === 'linux' && plan.helper ? polkitPolicy(plan) : undefined;

        function debOptions() {
            // The release engine is linked with +crt-static. On ARM64 it has no
            // dynamic symbol table. readelf reports that as an empty set of version
            // needs while still rejecting an invalid ELF or an unreadable file.
            const versions = plan.files
                .map(([, name]) =>
                    execFileSync('readelf', ['--version-info', path.join(payload, name)], { encoding: 'utf8', maxBuffer: 16 << 20 }),
                )
                .join('\n');
            const floor = linuxFloor(versions, preview);
            const beforeInstall = path.join(stage, 'preinst');
            writeFileSync(beforeInstall, preinst(plan));
            const beforeRemove = path.join(stage, 'prerm');
            writeFileSync(beforeRemove, prerm(plan));
            const fpm = ['--exclude', '*/resources/apparmor-profile', '--before-install', beforeInstall, '--before-remove', beforeRemove];
            if (policy) {
                const file = path.join(stage, 'update.policy');
                writeFileSync(file, policy.text);
                chmodSync(file, 0o644);
                chmodSync(path.join(payload, plan.helper), 0o755);
                fpm.push(file + '=' + policy.path);
            }
            return {
                packageName,
                // electron-builder's defaults chmod chrome-sandbox and install a
                // Chromium user-namespace policy. GPUI ships neither component.
                afterInstall: path.join(desktop, 'scripts/deb/postinst.tpl'),
                afterRemove: path.join(desktop, 'scripts/deb/postrm.tpl'),
                fpm,
                depends: [
                    'libc6 (>= ' + floor + ')',
                    'libxcb1',
                    'libxkbcommon0',
                    'libxkbcommon-x11-0',
                    'libwayland-client0',
                    'libvulkan1',
                    'libfontconfig1',
                    'libfreetype6',
                ],
                recommends: [
                    'mesa-vulkan-drivers',
                    'xdg-desktop-portal',
                    'xdg-desktop-portal-backend',
                    // `lpstat` and `lp` print where no portal answers.
                    'cups-client',
                    // Without it the app sends the user to the download page.
                    ...(policy ? ['pkexec'] : []),
                    // Its notify-send says that an installation hangs.
                    ...(policy ? ['libnotify-bin'] : []),
                ],
            };
        }

        const config = {
            appId,
            productName,
            copyright: shipping.copyright,
            // The builder requires an Electron version even with --prepackaged.
            electronVersion: '44.9.1',
            directories: { output: installers, ...(store && { buildResources: path.join(root, 'build') }) },
            artifactName: prefix + '-${version}-${arch}.${ext}',
            publish: null,
            ...(plan.buildsAssociations && { fileAssociations: shipping.fileAssociations }),
            mac: {
                identity: null,
                notarize: false,
                icon: 'icon.icns',
                minimumSystemVersion: shipping.mac.minimumSystemVersion,
                target: ['dmg', 'zip'],
            },
            dmg: macDmgOptions(shipping, artwork),
            win: {
                artifactName: prefix + '-${version}-${arch}-setup.${ext}',
                executableName: executable,
                icon: 'icon.ico',
                signExecutable: Boolean(platformPackagerFactory),
                forceCodeSigning: Boolean(platformPackagerFactory),
                target: [store ? 'appx' : 'nsis'],
                ...(plan.expected.windowsPublisher && { signtoolOptions: { publisherName: [plan.expected.windowsPublisher] } }),
            },
            ...(store && { appx: shipping.appx }),
            nsis: {
                oneClick: false,
                allowToChangeInstallationDirectory: true,
                perMachine: false,
                packElevateHelper: false,
                ...(plan.direct && {
                    include: stable ? path.join(desktop, 'scripts/windows/stable.nsh') : path.join(root, shipping.nsis.include),
                }),
            },
            linux: {
                icon: 'icon.png',
                category: shipping.linux.category,
                executableName: executable,
                maintainer: shipping.linux.maintainer,
                vendor: shipping.linux.vendor,
                synopsis: shipping.linux.synopsis + (preview ? ' (native preview)' : ''),
                description: shipping.linux.description,
                // The window's app ID (Identity::package_name), so the dock groups it
                // with this entry.
                desktop: { entry: { ...shipping.linux.desktop.entry, StartupWMClass: packageName } },
                // The desktop entry lists the types. Only the user sets a default.
                mimeTypes: linuxMimeTypes(shipping),
                target: ['deb'],
            },
            deb: process.platform === 'linux' ? debOptions() : undefined,
        };

        // Nsis7z silently skips PE files in BCJ2 streams. Match the shipping afterPack hook.
        process.env.ELECTRON_BUILDER_7Z_FILTER = 'BCJ';
        // The patched builder keeps the NSIS payload non-solid for any dictionary size.
        process.env.ELECTRON_BUILDER_NSIS_DICT_MB = '32';
        // The release job's system fpm packs the .deb through tar and xz. (The builder's bundled
        // fpm overwrites XZ_OPT.) Ubuntu 22.04 cannot read xz's ARM64 filter.
        if (process.platform === 'linux') {
            const filter = process.arch === 'x64' ? '--x86 ' : '';
            process.env.XZ_OPT = `--threads=1 ${filter}--lzma2=preset=6,dict=32MiB`;
        }
        const platform = { darwin: Platform.MAC, linux: Platform.LINUX, win32: Platform.WINDOWS }[process.platform];
        const arch = { arm64: Arch.arm64, x64: Arch.x64 }[process.arch];
        const artifacts = await build({
            projectDir: stage,
            prepackaged,
            targets: platform.createTarget(null, arch),
            config,
            publish: 'never',
            platformPackagerFactory,
        });
        checkBinaries();
        if (mac && plan.signed) {
            verifyMacPackages({ plan, installers, prepackaged, stage, root });
        }
        if (windows && plan.direct) {
            verifyWindowsInstaller(plan, installers);
        }
        if (process.platform === 'linux') {
            const file = path.join(installers, prefix + '-' + version + '-' + (process.arch === 'x64' ? 'amd64' : 'arm64') + '.deb');
            for (const [field, expected] of Object.entries({
                Package: packageName,
                Version: version.replace('-', '~'),
                Architecture: process.arch === 'x64' ? 'amd64' : 'arm64',
            })) {
                if (execFileSync('dpkg-deb', ['--field', file, field], { encoding: 'utf8' }).trim() !== expected) {
                    throw new Error('Unexpected Debian ' + field);
                }
            }
            const control = path.join(stage, 'control');
            execFileSync('dpkg-deb', ['--control', file, control]);
            if (readFileSync(path.join(control, 'preinst'), 'utf8') !== preinst(plan)) {
                throw new Error('Unexpected Debian preinst');
            }
            if (readFileSync(path.join(control, 'prerm'), 'utf8') !== prerm(plan)) {
                throw new Error('Unexpected Debian prerm');
            }
            const scripts = ['prerm', 'postinst', 'postrm'].map((name) => readFileSync(path.join(control, name), 'utf8')).join('\n');
            if (/update-alternatives/u.test(readFileSync(path.join(control, 'postrm'), 'utf8'))) {
                throw new Error('postrm must not remove update-alternatives after files are deleted');
            }
            const desktopFile = path.join(stage, 'desktop-check');
            mkdirSync(desktopFile, { recursive: true });
            execFileSync('dpkg-deb', ['-x', file, desktopFile]);
            const desktopEntry = readFileSync(path.join(desktopFile, 'usr/share/applications', executable + '.desktop'), 'utf8');
            if (!desktopEntry.includes('Comment=' + shipping.linux.description)) {
                throw new Error('Unexpected desktop Comment in Debian package');
            }
            const listing = execFileSync('dpkg-deb', ['--contents', file], { encoding: 'utf8' });
            if (/chrome-sandbox|apparmor-profile|apparmor_parser|userns|\bunshare\b/u.test(scripts + listing)) {
                throw new Error('Unexpected Chromium sandbox integration in native Debian package');
            }
            // Root starts the helper, so nobody else may change it or its policy.
            const own = policy
                ? [
                      ['-rwxr-xr-x', policy.helper],
                      ['-rw-r--r--', policy.path],
                  ]
                : [];
            for (const [mode, name] of own) {
                const entry = listing.split('\n').find((line) => line.endsWith(' .' + name)) ?? '';
                if (!/^(?:0\/0|root\/root) /u.test(entry.replace(mode + ' ', ''))) {
                    throw new Error('Unexpected updater file in the Debian package: ' + (entry || name));
                }
            }
        }
        // The Electron DMG notarizer can rewrite its own manifests. Generate
        // the ZIP-only feed after every installer has its final signature.
        const metadata = updateMetadata(plan, installers);
        if (metadata) {
            writeFileSync(path.join(installers, metadata.name), metadata.text, { flag: 'wx' });
        }
        const files = Object.fromEntries(plan.files.map(([, name]) => [name, sha256(path.join(payload, name))]));
        writeFileSync(
            path.join(out, 'native-package.json'),
            JSON.stringify(
                {
                    schemaVersion: 1,
                    identity,
                    appId,
                    version,
                    platform: plan.platform,
                    arch: plan.arch,
                    files,
                    notices: sha256(notices),
                },
                null,
                2,
            ) + '\n',
            { flag: 'wx' },
        );
        for (const artifact of artifacts.filter((file) => existsSync(file) && !file.endsWith('.blockmap'))) {
            console.log(artifact);
        }
    }
} catch (error) {
    recordFailureDiagnostic(error);
    throw error;
}
