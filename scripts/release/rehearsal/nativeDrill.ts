/** Build on a protected hosted runner. The workflow owns artifact upload. */
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import * as v from 'valibot';
import { stageNativeLeg, type INativeBuild } from '../nativeArtifacts';
import { verifyNativeFeed } from '../nativeFeed';
import { requireSigningRunner } from './hostedRunner';

/**
 * Redacts signing credentials and flag arguments from package failure
 * diagnostics before printing them to hosted release job logs.
 */
export function scrubPackageDiagnostics(text: string, secrets: readonly (string | undefined)[] = []): string {
    let scrubbed = text.trim();
    const uniqueSecrets = new Set<string>();
    for (const value of secrets) {
        if (typeof value === 'string' && value.length >= 4) {
            uniqueSecrets.add(value);
        }
    }
    const values = [...uniqueSecrets].sort((left, right) => right.length - left.length);
    for (const secret of values) {
        scrubbed = scrubbed.replaceAll(secret, '[REDACTED]');
    }
    scrubbed = scrubbed
        .replace(
            /(\b(?:WIN_CSC_LINK|WIN_CSC_KEY_PASSWORD|MAC_CSC_LINK|MAC_CSC_KEY_PASSWORD|CSC_LINK|CSC_KEY_PASSWORD|APPLE_API_KEY|APPLE_API_KEY_ID|APPLE_API_ISSUER|GH_TOKEN|GITHUB_TOKEN)\s*=\s*)(\S+)/giu,
            '$1[REDACTED]',
        )
        .replace(/((?:^|\s)(?:\/p|-p|--password|--key|--key-id|--issuer)\s+)("[^"]*"|'[^']*'|\S+)/giu, '$1[REDACTED]')
        .replace(/[A-Za-z0-9+/]{64,}={0,2}/gu, '[REDACTED]');
    return scrubbed;
}

const platform = v.parse(v.picklist(['darwin', 'linux', 'win32']), process.platform);
const arch = v.parse(v.picklist(['x64', 'arm64']), process.arch);
const target = { platform, arch };
const runner = {
    darwin: { os: 'macOS', platform: 'mac' },
    linux: { os: 'Linux', platform: 'linux' },
    win32: { os: 'Windows', platform: 'win' },
} as const satisfies Readonly<Record<typeof platform, { readonly os: string; readonly platform: string }>>;

function validateCheckout(identity: INativeBuild['identity']) {
    const sha = requireSigningRunner(process.env, runner[platform].os, identity, process.env.EVB_RELEASE_VERSION);
    const actual = execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
    if (
        actual !== (platform === 'darwin' && identity === 'stable' ? process.env.GITHUB_SHA : sha) ||
        process.env.EVB_RELEASE_TARGET_PLATFORM !== runner[platform].platform ||
        process.env.EVB_RELEASE_TARGET_ARCH !== arch
    ) {
        throw new Error('The native checkout or host differs from the release matrix');
    }
    return sha;
}

function takeSigningEnvironment() {
    const signing: NodeJS.ProcessEnv = {};
    // configure-macos-signing.sh writes the API key to a private file, and
    // import-macos-codesign-certificate.sh has already installed the identity.
    if (platform === 'darwin') {
        signing.APPLE_API_KEY = process.env.APPLE_API_KEY_PATH;
        signing.APPLE_API_KEY_ID = process.env.APPLE_API_KEY_ID_ENV;
        signing.APPLE_API_ISSUER = process.env.APPLE_API_ISSUER_ENV;
    } else if (platform === 'win32') {
        signing.WIN_CSC_LINK = process.env.WIN_CSC_LINK;
        signing.WIN_CSC_KEY_PASSWORD = process.env.WIN_CSC_KEY_PASSWORD;
    }
    delete process.env.APPLE_API_KEY_PATH;
    delete process.env.APPLE_API_KEY_ID_ENV;
    delete process.env.APPLE_API_ISSUER_ENV;
    delete process.env.MAC_CSC_LINK;
    delete process.env.MAC_CSC_KEY_PASSWORD;
    delete process.env.WIN_CSC_LINK;
    delete process.env.WIN_CSC_KEY_PASSWORD;
    return signing;
}

async function run(script: string, args: string[], env: NodeJS.ProcessEnv, secrets: readonly (string | undefined)[] = []) {
    // Only the unsigned Linux packager can forward raw child stdio. Windows
    // and macOS package tools can echo signing arguments on failure, so
    // package.mjs writes plain error messages to EVB_PACKAGE_DIAGNOSTICS_FILE
    // and we scrub any secret values before logging on failure.
    const diagnosticsFile = env.EVB_PACKAGE_DIAGNOSTICS_FILE;
    const child = spawn(process.execPath, ['desktop/scripts/' + script, ...args], {
        env,
        stdio: script === 'build-payload.mjs' || platform === 'linux' ? 'inherit' : 'ignore',
        windowsHide: true,
    });
    const [status, signal] = await once(child, 'close');
    if (status !== 0) {
        let detail = '';
        if (diagnosticsFile && platform !== 'linux') {
            try {
                const raw = await readFile(diagnosticsFile, 'utf8');
                detail = scrubPackageDiagnostics(raw, [...secrets, process.env.GH_TOKEN, process.env.GITHUB_TOKEN]);
                if (detail) {
                    process.stderr.write(`${script} failed:\n${detail}\n`);
                }
            } catch {
                // No diagnostics file written before exit.
            }
        }
        const summary = detail ? ': ' + (detail.split(/\r?\n/u)[0] ?? detail) : '';
        throw new Error('Native packaging failed in ' + script + ' (' + String(status ?? signal) + ')' + summary);
    }
}

async function buildLeg(build: INativeBuild, out: string, stage: string, signing: NodeJS.ProcessEnv, feedEnv: NodeJS.ProcessEnv) {
    // Compiled on other runners. Nothing of it may start beside the signing keys.
    const verifiedMac = platform === 'darwin' && build.identity !== 'rehearsal';
    const bin = verifiedMac ? join(v.parse(v.string(), process.env.RUNNER_TEMP), 'verified-mac') : out + '-bin';
    const args = ['--identity', build.identity, '--version', build.version, '--bin', bin];
    if (!verifiedMac) {
        console.log('Building native payload', build.version);
        await run('build-payload.mjs', args, { ...process.env, ...feedEnv });
    }
    console.log('Packaging native payload', build.version);
    const diagnosticsFile = out + '-diagnostics.txt';
    const signingValues = Object.values(signing);
    try {
        await run(
            'package.mjs',
            [...args, '--out', out],
            { ...process.env, ...signing, EVB_PACKAGE_DIAGNOSTICS_FILE: diagnosticsFile },
            signingValues,
        );
    } finally {
        await rm(diagnosticsFile, { force: true });
    }
    await stageNativeLeg(target, build, join(out, 'installers'), stage);
    await verifyNativeFeed(target, build.version, stage, build.identity);
}

async function rehearse(directory: string, commit: string, signing: NodeJS.ProcessEnv) {
    const { hostRelease, verifyHostRelease } = await import('./nativeMatrix');
    const { startPrivateUpdateFeed } = await import('./privateUpdateFeed');
    const { fetchAccountModels } = await import('./installedAccount');
    const { exerciseInstalledUpdates } = await import('./installedUpgrade');
    // All legs use the same day, even across midnight.
    const date = execFileSync('git', ['show', '-s', '--format=%cs', 'HEAD'], { encoding: 'utf8' }).trim().replaceAll('-', '');
    const builds = [2, 3, 4].map((slot) => {
        const version = '0.0.1-nightly.' + date + '.' + slot;
        const out = join(directory, version);
        return { version, tag: 'next-v' + version, out, stage: out + '-delivery' };
    });
    const models = await fetchAccountModels();
    const feed = await startPrivateUpdateFeed({
        workDir: join(directory, 'feed'),
        releases: [],
        policy: { activeNextTag: null },
        deferred: new Map(builds.map(({ tag, stage }) => [tag, () => hostRelease(target, tag, stage)])),
    });
    try {
        for (const { version, tag, out, stage } of builds) {
            await buildLeg({ identity: 'rehearsal', version, commit }, out, stage, signing, {
                EVB_REHEARSAL_ORIGIN: feed.httpsOrigin,
                EVB_REHEARSAL_CA_DER: feed.tls.caDerPath,
                // The drill proves install and update behavior of throwaway
                // builds. Only the published package needs full optimization.
                EVB_FAST_PAYLOAD: '1',
            });
            const delivered = await verifyHostRelease(feed, target, tag, stage);
            console.log(JSON.stringify({ target, tag, commit, delivered }));
        }
        await exerciseInstalledUpdates(target, directory, feed, builds, models);
    } finally {
        await feed.close();
    }
}

async function main() {
    const identity = v.parse(
        v.picklist(['stable', 'native-nightly', 'nightly', 'rehearsal']),
        process.env.EVB_RELEASE_DESKTOP === 'native' ? process.env.EVB_RELEASE_IDENTITY : 'rehearsal',
    );
    const commit = validateCheckout(identity);
    const signing = takeSigningEnvironment();
    const temp = v.parse(v.pipe(v.string(), v.nonEmpty()), process.env.RUNNER_TEMP);
    const directory = await mkdtemp(join(temp, 'evb-native-'));
    try {
        if (identity !== 'rehearsal') {
            const version = v.parse(v.string(), process.env.EVB_RELEASE_VERSION);
            await buildLeg({ identity, version, commit }, join(directory, version), 'native-nightly-assets', signing, {});
        } else {
            await rehearse(directory, commit, signing);
        }
    } finally {
        await rm(directory, { recursive: true, force: true, maxRetries: 3 });
    }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    await main();
}
