// D12 and D18. Build the installer around the identity compiled into its
// executables. Nothing in a command line or a package can enable an updater
// that was compiled for a different distribution.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import * as v from 'valibot';
import { stringify } from 'yaml';
import { isReleaseTagForChannel, parseNightlyTag } from '../../packages/contracts/releaseChannels.mjs';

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

export function requireSigningRunner(env, os) {
    if (
        env.GITHUB_WORKFLOW_REF !== 'evb0110/evb-viewer/.github/workflows/release.yml@refs/heads/main' ||
        env.RUNNER_ENVIRONMENT !== 'github-hosted' ||
        env.RUNNER_OS !== os ||
        env.GITHUB_EVENT_NAME !== 'workflow_dispatch' ||
        env.EVB_RELEASE_CHANNEL !== 'nightly' ||
        env.EVB_NATIVE_DRILL !== 'true'
    ) {
        throw new Error('Native signing requires the hosted Nightly rehearsal on protected main');
    }
}

export function reserveOutput(directory) {
    mkdirSync(path.dirname(directory), { recursive: true });
    // This also refuses links (including broken ones), a concurrent writer
    // and a caller accidentally pointing --out at its own working directory.
    mkdirSync(directory);
}

export function hostPackagePlan({ identity, version }) {
    return packagePlan({
        identity,
        version,
        platform: process.platform,
        arch: process.arch,
        env: process.env,
        developmentVersion: /^version = "(.+)"$/mu.exec(readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8'))?.[1],
    });
}

export function packagePlan({ identity = 'next', version, platform, arch, developmentVersion, env }) {
    const preview = identity === 'next';
    const store = identity === 'store';
    const rehearsal = identity === 'rehearsal';
    const mac = platform === 'darwin';
    const windows = platform === 'win32';
    if ((!mac && !windows && platform !== 'linux') || !['x64', 'arm64'].includes(arch) || (mac && arch !== 'arm64')) {
        throw new Error('Unsupported native package target');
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
    } else {
        const nightly = parseNightlyTag(`v${version}`);
        if (!nightly || (!rehearsal && identity !== 'nightly')) {
            throw new Error('Direct native packages require a dated Nightly version');
        }
        if (rehearsal !== (nightly.baseVersion === '0.0.1')) {
            throw new Error('Only private rehearsals may use the reserved 0.0.1 release line');
        }
        if (
            !rehearsal &&
            (env.GITHUB_WORKFLOW_REF !== 'evb0110/evb-viewer/.github/workflows/release.yml@refs/heads/main' ||
                env.EVB_RELEASE_CHANNEL !== 'nightly' ||
                env.EVB_NATIVE_DRILL !== 'true')
        ) {
            throw new Error('Native Nightly packages are restricted to release workflow drills');
        }
    }
    const direct = !preview && !store;
    const productName = preview ? 'EVB Viewer Next' : 'EVB Viewer';
    const packageName = preview ? 'evb-viewer-next' : 'evb-viewer';
    const executable = !preview && (windows || mac) ? productName : packageName;
    const extension = windows ? '.exe' : '';
    const helper = direct && (windows || mac) ? (windows ? 'evb-update-launcher' : 'evb-update-helper') : undefined;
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
    const macTeam = direct && mac ? env.EVB_MACOS_DEVELOPER_TEAM_ID : null;
    if (direct && mac && !/^[A-Z0-9]{10}$/u.test(macTeam ?? '')) {
        throw new Error('A pinned Developer ID team is required');
    }
    const windowsPublisher = direct && windows ? env.EVB_WINDOWS_UPDATER_PUBLISHER || null : null;
    const distribution = preview ? 'next' : store ? 'store' : 'direct';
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
        helper,
        files,
        appId: preview ? 'com.evb.viewer.next' : 'com.evb.viewer',
        prefix: preview ? 'EVB-Viewer-Next' : 'EVB-Viewer',
        expected: {
            version,
            distribution,
            platform: mac ? 'macos' : windows ? 'windows' : 'linux',
            arch: arch === 'arm64' ? 'aarch64' : 'x86_64',
            release: !preview,
            rehearsal: rehearsal && Boolean(helper),
            macTeam,
            windowsPublisher,
        },
    };
}

export function verifyBuild(plan, binary, raw) {
    const info = v.parse(buildInfo, raw);
    for (const [key, value] of Object.entries({ ...plan.expected, binary })) {
        if (info[key] !== value) {
            throw new Error(`${binary} has the wrong compiled ${key}`);
        }
    }
    return info;
}

export function linuxFloor(symbols, preview) {
    const versions = [...symbols.matchAll(/\bGLIBC_(\d+)\.(\d+)(?:\.(\d+))?\b/gu)]
        .map((match) => match.slice(1).map((part) => Number(part ?? 0)))
        .sort(([a, b, c], [x, y, z]) => a - x || b - y || c - z);
    const newest = versions.at(-1);
    if (!newest) {
        throw new Error('No glibc symbol versions in the Linux binaries');
    }
    const [major, minor, patch] = newest;
    if (!preview && (major > 2 || (major === 2 && (minor > 35 || (minor === 35 && patch > 0))))) {
        throw new Error('The native deb requires a glibc newer than 2.35');
    }
    return (patch ? newest : newest.slice(0, 2)).join('.');
}

// The selector and Electron both need the legacy path and SHA-512 as well
// as files[]. Generate them from the final installer, after signing.
export function updateMetadata(plan, installers) {
    const mac = plan.platform === 'darwin';
    if (!plan.direct || (!mac && plan.platform !== 'win32')) {
        return undefined;
    }
    const url = `EVB-Viewer-${plan.version}-${plan.arch}${mac ? '.zip' : '-setup.exe'}`;
    const data = readFileSync(path.join(installers, url));
    if (!data.length) {
        throw new Error('Empty native update artifact');
    }
    const sha512 = createHash('sha512').update(data).digest('base64');
    return {
        name: mac ? 'latest-mac.yml' : `latest-win-${plan.arch}.yml`,
        text: stringify(
            {
                version: plan.version,
                files: [{ url, sha512, size: data.length }],
                path: url,
                sha512,
                releaseDate: new Date().toISOString(),
            },
            { lineWidth: 0 },
        ),
    };
}
