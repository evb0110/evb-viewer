// The digest travels through a job output, independently of the files.
// The `signed` subcommand runs in check_mac without pnpm or node_modules.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, chmodSync, copyFileSync, lstatSync, mkdirSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isReleaseTagForChannel, parseNightlyTag } from '../../packages/contracts/releaseChannels.mjs';

const BUILD_INFO_KEYS = Object.freeze([
    'binary',
    'version',
    'distribution',
    'platform',
    'arch',
    'release',
    'fixture',
    'debug',
    'macTeam',
    'windowsPublisher',
]);

function verifyMacBuildInfo(expected, binary, raw) {
    if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
        throw new Error(`${binary} returned invalid build info`);
    }
    const keys = Object.keys(raw);
    if (keys.length !== BUILD_INFO_KEYS.length || BUILD_INFO_KEYS.some((key) => !Object.prototype.hasOwnProperty.call(raw, key))) {
        throw new Error(`${binary} returned unexpected build info keys`);
    }
    for (const [key, value] of Object.entries({ ...expected, binary, fixture: false, debug: false })) {
        if (raw[key] !== value) {
            throw new Error(`${binary} has the wrong compiled ${key}`);
        }
    }
}

export function signedMacPlan(env, platform = process.platform, arch = process.arch) {
    if (platform !== 'darwin' || arch !== 'arm64') {
        throw new Error('Unsupported native package target');
    }
    const identity = env.EVB_RELEASE_IDENTITY;
    const version = env.EVB_RELEASE_VERSION;
    if (
        env.GITHUB_WORKFLOW_REF !== 'evb0110/evb-viewer/.github/workflows/release.yml@refs/heads/main' ||
        env.GITHUB_REF !== 'refs/heads/main' ||
        env.GITHUB_REF_PROTECTED !== 'true' ||
        env.GITHUB_EVENT_NAME !== 'workflow_dispatch' ||
        !/^[0-9a-f]{40}$/u.test(env.GITHUB_SHA ?? '') ||
        env.RUNNER_ENVIRONMENT !== 'github-hosted' ||
        env.RUNNER_OS !== 'macOS' ||
        env.EVB_RELEASE_DESKTOP !== 'native' ||
        (env.EVB_RELEASE_DRY_RUN !== 'true' && env.EVB_RELEASE_DRY_RUN !== 'false')
    ) {
        throw new Error('Native signing requires a protected release run on a hosted runner');
    }
    if (identity === 'stable') {
        if (
            env.EVB_RELEASE_CHANNEL !== 'stable' ||
            !/^[0-9a-f]{40}$/u.test(env.EVB_RELEASE_TARGET_SHA ?? '') ||
            !isReleaseTagForChannel('v' + version, 'stable')
        ) {
            throw new Error('The package identity does not match the selected stable delivery path');
        }
    } else if (identity === 'native-nightly') {
        const slot = parseNightlyTag('v' + version);
        if (
            env.EVB_RELEASE_CHANNEL !== 'nightly' ||
            env.GITHUB_SHA !== env.EVB_RELEASE_TARGET_SHA ||
            env.EVB_RELEASE_DRY_RUN !== 'false' ||
            !slot ||
            slot.baseVersion === '0.0.1'
        ) {
            throw new Error('The package identity does not match the selected Nightly delivery path');
        }
    } else {
        throw new Error('Direct native packages require a stable or dated Nightly identity');
    }
    const macTeam = env.EVB_MACOS_DEVELOPER_TEAM_ID;
    if (!/^[A-Z0-9]{10}$/u.test(macTeam ?? '')) {
        throw new Error('A pinned Developer ID team is required');
    }
    return {
        identity,
        version,
        executable: 'EVB Viewer',
        helper: 'evb-update-helper',
        expected: {
            version,
            distribution: 'stable',
            platform: 'macos',
            arch: 'aarch64',
            release: true,
            macTeam,
            windowsPublisher: null,
        },
    };
}

export function macPartDigest(directory, part, plan, env) {
    const names =
        part === 'app'
            ? ['evb-viewer-next', plan.helper, plan.legacyLauncher, 'THIRD-PARTY-NOTICES.txt'].filter(Boolean)
            : ['evb-engine', 'pdf-print-dialog'];
    const files = readdirSync(directory).sort();
    if (!['app', 'engine'].includes(part) || JSON.stringify(files) !== JSON.stringify(names.sort())) {
        throw new Error('Unexpected Mac payload contents for ' + part);
    }
    const hashes = files.map((name) => {
        const file = path.join(directory, name);
        const stat = lstatSync(file);
        if (!stat.isFile() || !stat.size) {
            throw new Error('Invalid Mac payload file ' + name);
        }
        return [name, createHash('sha256').update(readFileSync(file)).digest('hex')];
    });
    const binding = [
        env.GITHUB_RUN_ID,
        env.GITHUB_RUN_ATTEMPT,
        env.EVB_RELEASE_TARGET_SHA,
        plan.identity,
        plan.version,
        plan.platform,
        plan.arch,
        plan.expected.macTeam,
        part,
        hashes,
    ];
    return createHash('sha256').update(JSON.stringify(binding)).digest('hex');
}

export function verifyMacPrograms(plan, directory, app) {
    const read = (name, flag) => execFileSync(path.join(directory, name), [flag], { encoding: 'utf8', timeout: 15000 }).trim();
    verifyMacBuildInfo(plan.expected, 'evb-viewer-next', JSON.parse(read(app, '--build-info')));
    verifyMacBuildInfo(plan.expected, plan.helper, JSON.parse(read(plan.helper, '--build-info')));
    if (read(app, '--version') !== plan.version) {
        throw new Error('Wrong Mac viewer version');
    }
}

export function assembleMacParts(root, output, plan, env) {
    mkdirSync(path.dirname(output), { recursive: true });
    mkdirSync(output);
    for (const part of ['app', 'engine']) {
        const directory = path.join(root, part);
        if (macPartDigest(directory, part, plan, env) !== env['MAC_' + part.toUpperCase() + '_DIGEST']) {
            throw new Error('Mismatched Mac release input ' + part);
        }
        for (const name of readdirSync(directory)) {
            const file = path.join(output, name);
            copyFileSync(path.join(directory, name), file);
            chmodSync(file, name === 'THIRD-PARTY-NOTICES.txt' ? 0o644 : 0o755);
        }
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const [, , command, directory] = process.argv;
    const env = process.env;
    if (command === 'signed') {
        const plan = signedMacPlan(env);
        verifyMacPrograms(plan, directory, plan.executable);
    } else {
        const { hostPackagePlan } = await import('./package-plan.mjs');
        const plan = hostPackagePlan({ identity: env.EVB_RELEASE_IDENTITY, version: env.EVB_RELEASE_VERSION });
        if (command === 'assemble') {
            assembleMacParts(directory, path.join(env.RUNNER_TEMP, 'verified-mac'), plan, env);
        } else {
            if (execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim() !== env.EVB_RELEASE_TARGET_SHA) {
                throw new Error('Wrong Mac builder checkout');
            }
            if (command === 'app') {
                verifyMacPrograms(plan, directory, 'evb-viewer-next');
            }
            appendFileSync(env.GITHUB_OUTPUT, command + '=' + macPartDigest(directory, command, plan, env) + '\n');
        }
    }
}
