// D12 and D18. Build the installer around the identity compiled into its
// executables. Nothing in a command line or a package can enable an updater
// that was compiled for a different distribution.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import * as v from 'valibot';
import { stringify } from 'yaml';
import { isPrivateDrillVersion, isReleaseTagForChannel, parseNightlyTag } from '../../packages/contracts/releaseChannels.mjs';
import { compareNumericVersions, extractRequiredGlibcVersions } from '../../scripts/release/assert-linux-glibc-baseline.mjs';
import { windowsFloor } from '../../scripts/release/desktopReleaseFiles.mjs';
import { nativeInstallerNames } from '../../scripts/release/nativeArtifacts.ts';
import { requireSigningRunner } from '../../scripts/release/rehearsal/hostedRunner.ts';

const buildInfo = v.strictObject({
    binary: v.string(),
    version: v.string(),
    distribution: v.string(),
    platform: v.string(),
    arch: v.string(),
    release: v.boolean(),
    rehearsal: v.boolean(),
    fixture: v.literal(false),
    debug: v.literal(false),
    macTeam: v.nullable(v.string()),
    windowsPublisher: v.nullable(v.string()),
});

// Used solely by `package.mjs --check-only --allow-debug` on `--identity next`
// dry-runs at CI breakpoints; all real packages enforce `debug: v.literal(false)`.
const dryRunDebugBuildInfo = v.strictObject({
    ...buildInfo.entries,
    debug: v.boolean(),
});

export function reserveOutput(directory) {
    mkdirSync(path.dirname(directory), { recursive: true });
    // This also refuses links (including broken ones), a concurrent writer
    // and a caller accidentally pointing --out at its own working directory.
    mkdirSync(directory);
}

export function hostPackagePlan({ identity, version, unsigned, drill }) {
    return packagePlan({
        identity,
        version,
        unsigned,
        drill,
        platform: process.platform,
        arch: process.arch,
        env: process.env,
        developmentVersion: /^version = "(.+)"$/mu.exec(readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8'))?.[1],
    });
}

export function packagePlan({ identity = 'next', version, unsigned = false, drill = false, platform, arch, developmentVersion, env }) {
    const preview = identity === 'next';
    const store = identity === 'store';
    const rehearsal = identity === 'rehearsal';
    const stable = identity === 'stable';
    const viewer = stable || identity === 'native-nightly';
    const mac = platform === 'darwin';
    const windows = platform === 'win32';
    if ((!mac && !windows && platform !== 'linux') || !['x64', 'arm64'].includes(arch) || (mac && arch !== 'arm64')) {
        throw new Error('Unsupported native package target');
    }
    if (unsigned && !stable) {
        throw new Error('Only a stable trial build may skip signing');
    }
    if (drill && !unsigned) {
        throw new Error('A private feed drill of EVB Viewer is always unsigned');
    }
    if (preview) {
        version ??= developmentVersion;
        if (!isReleaseTagForChannel(`v${version}`, 'stable') || version !== developmentVersion) {
            throw new Error('Next must use the desktop crate version');
        }
    } else if (store) {
        if (!windows || !isReleaseTagForChannel(`v${version}`, 'stable')) {
            throw new Error('Store validation requires Windows and a numeric version');
        }
    } else if (stable) {
        if (!isReleaseTagForChannel(`v${version}`, 'stable')) {
            throw new Error('EVB Viewer requires a numeric version');
        }
        if (isPrivateDrillVersion(version) !== drill) {
            throw new Error('Versions 999.0.1 to 999.0.65535 are for private feed drills only');
        }
        if (!unsigned) {
            requireSigningRunner(env, mac ? 'macOS' : windows ? 'Windows' : 'Linux', identity, version);
        }
    } else {
        const nightly = parseNightlyTag(`v${version}`);
        if (!nightly || (!rehearsal && !viewer && identity !== 'nightly')) {
            throw new Error('Direct native packages require a dated Nightly version');
        }
        if (rehearsal !== (nightly.baseVersion === '0.0.1')) {
            throw new Error('Only private rehearsals may use the reserved 0.0.1 release line');
        }
        if (!rehearsal) {
            requireSigningRunner(env, mac ? 'macOS' : windows ? 'Windows' : 'Linux', identity, version);
        }
    }
    const direct = !preview && !store;
    // The Electron app's names, so this build takes its place.
    const shipping = store || viewer;
    const productName = shipping ? 'EVB Viewer' : 'EVB Viewer Next';
    const packageName = shipping ? 'evb-viewer' : 'evb-viewer-next';
    const executable = shipping && (windows || mac) ? productName : packageName;
    const extension = windows ? '.exe' : '';
    const helper = direct ? (windows ? 'evb-update-launcher' : 'evb-update-helper') : undefined;
    // Installed Electron versions start the updated app through this.
    const legacyLauncher = viewer && mac ? 'evb-shipit' : undefined;
    const files = [
        ['evb-viewer-next' + extension, executable + extension],
        ['evb-engine' + extension, 'evb-engine' + extension],
    ];
    if (mac) {
        files.push(['pdf-print-dialog', 'pdf-print-dialog']);
    }
    if (windows) {
        files.push(['evb-windows-job-launcher.exe', 'evb-windows-job-launcher.exe'], ['vcruntime140.dll', 'vcruntime140.dll']);
    }
    if (helper) {
        files.push([helper + extension, helper + extension]);
    }
    const signed = direct && !unsigned;
    const macTeam = signed && mac ? env.EVB_MACOS_DEVELOPER_TEAM_ID : null;
    if (signed && mac && !/^[A-Z0-9]{10}$/u.test(macTeam ?? '')) {
        throw new Error('A pinned Developer ID team is required');
    }
    const windowsPublisher = signed && windows ? env.EVB_WINDOWS_UPDATER_PUBLISHER || null : null;
    const distribution = preview ? 'next' : viewer ? 'stable' : store ? 'store' : 'direct';
    return {
        identity,
        version,
        platform,
        arch,
        productName,
        packageName,
        executable,
        extension,
        direct,
        signed,
        helper,
        legacyLauncher,
        // The builder writes the types itself, as it did for the Electron app.
        // macOS and Linux list them in the bundle and the desktop entry.
        buildsAssociations: shipping && windows,
        files,
        appId: shipping ? 'com.evb.viewer' : 'com.evb.viewer.next',
        prefix: shipping ? 'EVB-Viewer' : 'EVB-Viewer-Next',
        expected: {
            version,
            distribution,
            platform: mac ? 'macos' : windows ? 'windows' : 'linux',
            arch: arch === 'arm64' ? 'aarch64' : 'x86_64',
            release: !preview,
            rehearsal: drill || (rehearsal && Boolean(helper)),
            macTeam,
            windowsPublisher,
        },
    };
}

export function verifyBuild(plan, binary, raw, { allowDebug = false } = {}) {
    if (allowDebug && plan.identity !== 'next') {
        throw new Error('Debug binaries are never allowed for non-next packaging identities');
    }
    const info = v.parse(allowDebug ? dryRunDebugBuildInfo : buildInfo, raw);
    for (const [key, value] of Object.entries({ ...plan.expected, binary })) {
        if (info[key] !== value) {
            throw new Error(`${binary} has the wrong compiled ${key}`);
        }
    }
    return info;
}

// Multi-page DjVu files have their own type in shared-mime-info.
export function linuxMimeTypes(shipping) {
    return [...new Set([...shipping.fileAssociations.map(({ mimeType }) => mimeType), 'image/vnd.djvu+multipage'])];
}

export function linuxFloor(versionInfo, preview) {
    const newest = extractRequiredGlibcVersions(versionInfo).at(-1);
    if (!newest) {
        throw new Error('No glibc symbol versions in the Linux binaries');
    }
    if (!preview && compareNumericVersions(newest, '2.35') > 0) {
        throw new Error('The native deb requires a glibc newer than 2.35');
    }
    return newest;
}

// Generate the feed from the final installer, after signing. There is no
// blockmap: electron-updater then downloads the whole file. Its partial
// download has nothing to reuse from an Electron installer anyway.
export function updateMetadata(plan, installers) {
    const mac = plan.platform === 'darwin';
    if (!plan.direct || (!mac && plan.platform !== 'win32')) {
        return undefined;
    }
    const { primary, other } = nativeInstallerNames(plan, plan.version, plan.identity);
    const [url, name] = mac ? other : [primary, ...other];
    const data = readFileSync(path.join(installers, url));
    if (!data.length) {
        throw new Error('Empty native update artifact');
    }
    const sha512 = createHash('sha512').update(data).digest('base64');
    return {
        name,
        text: stringify(
            {
                version: plan.version,
                files: [{ url, sha512, size: data.length }],
                path: url,
                sha512,
                ...(plan.expected.distribution === 'stable' && !mac && { minimumSystemVersion: windowsFloor }),
                releaseDate: new Date().toISOString(),
            },
            { lineWidth: 0 },
        ),
    };
}
