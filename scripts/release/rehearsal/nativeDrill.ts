/** Build on a protected hosted runner. The workflow owns artifact upload. */
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, rm } from 'node:fs/promises';
import { join } from 'node:path';
import * as v from 'valibot';
import { stageNativeLeg, type INativeBuild } from '../nativeArtifacts';
import { requireSigningRunner } from './hostedRunner';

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
        actual !== sha ||
        process.env.EVB_RELEASE_TARGET_PLATFORM !== runner[platform].platform ||
        process.env.EVB_RELEASE_TARGET_ARCH !== arch
    ) {
        throw new Error('The native checkout or host differs from the release matrix');
    }
    return sha;
}

function takeSigningEnvironment() {
    const signing: NodeJS.ProcessEnv = {};
    const builder: NodeJS.ProcessEnv = {};
    // configure-macos-signing.sh writes the API key to a private file, and
    // import-macos-codesign-certificate.sh has already installed the identity.
    if (platform === 'darwin') {
        builder.CSC_LINK = process.env.MAC_CSC_LINK;
        builder.CSC_KEY_PASSWORD = process.env.MAC_CSC_KEY_PASSWORD;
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
    return { signing, builder };
}

async function run(script: string, args: string[], env: NodeJS.ProcessEnv) {
    // Only the unsigned Linux packager can forward its diagnostics. Windows
    // and macOS package tools can echo signing arguments on failure.
    const child = spawn(process.execPath, ['desktop/scripts/' + script, ...args], {
        env,
        stdio: script === 'build-payload.mjs' || platform === 'linux' ? 'inherit' : 'ignore',
        windowsHide: true,
    });
    const [status, signal] = await once(child, 'close');
    if (status !== 0) {
        throw new Error('Native packaging failed in ' + script + ' (' + String(status ?? signal) + ')');
    }
}

async function buildLeg(build: INativeBuild, out: string, stage: string, signing: NodeJS.ProcessEnv, feedEnv: NodeJS.ProcessEnv) {
    const args = ['--identity', build.identity, '--version', build.version, '--bin', out + '-bin'];
    console.log('Building native payload', build.version);
    await run('build-payload.mjs', args, { ...process.env, ...feedEnv });
    console.log('Packaging native payload', build.version);
    await run('package.mjs', [...args, '--out', out], { ...process.env, ...signing });
    await stageNativeLeg(target, build, join(out, 'installers'), stage);
}

async function rehearse(directory: string, commit: string, signing: NodeJS.ProcessEnv, builder: NodeJS.ProcessEnv) {
    const { hostRelease, verifyHostRelease } = await import('./nativeMatrix');
    const { startPrivateUpdateFeed } = await import('./privateUpdateFeed');
    const { fetchAccountModels } = await import('./installedAccount');
    const { packagePredecessor } = await import('./installedPredecessor');
    const { exerciseInstalledUpdates } = await import('./installedUpgrade');
    // All legs use the same day, even across midnight.
    const date = execFileSync('git', ['show', '-s', '--format=%cs', 'HEAD'], { encoding: 'utf8' }).trim().replaceAll('-', '');
    const builds = [2, 3, 4].map((slot) => {
        const version = '0.0.1-nightly.' + date + '.' + slot;
        const out = join(directory, version);
        return { version, tag: 'v' + version, out, stage: out + '-delivery' };
    });
    const models = await fetchAccountModels();
    const feed = await startPrivateUpdateFeed({
        workDir: join(directory, 'feed'),
        releases: [],
        policy: { activeNightlyTag: null },
        deferred: new Map(builds.map(({ tag, stage }) => [tag, () => hostRelease(target, tag, stage)])),
    });
    try {
        for (const { version, tag, out, stage } of builds) {
            await buildLeg({ identity: 'rehearsal', version, commit }, out, stage, signing, {
                EVB_REHEARSAL_ORIGIN: feed.httpsOrigin,
                EVB_REHEARSAL_CA_DER: feed.tls.caDerPath,
            });
            const delivered = await verifyHostRelease(feed, target, tag, stage);
            console.log(JSON.stringify({ target, tag, commit, delivered }));
        }
        const predecessor = await packagePredecessor(target, directory, '0.0.1-nightly.' + date + '.1', feed.httpOrigin, {
            ...signing,
            ...builder,
        });
        await exerciseInstalledUpdates(target, directory, feed, builds, predecessor, models);
    } finally {
        await feed.close();
    }
}

const identity = process.env.EVB_RELEASE_DESKTOP === 'native' ? 'nightly' : 'rehearsal';
const commit = validateCheckout(identity);
const { signing, builder } = takeSigningEnvironment();
const temp = v.parse(v.pipe(v.string(), v.nonEmpty()), process.env.RUNNER_TEMP);
const directory = await mkdtemp(join(temp, 'evb-native-'));
try {
    if (identity === 'nightly') {
        const version = v.parse(v.string(), process.env.EVB_RELEASE_VERSION);
        await buildLeg({ identity, version, commit }, join(directory, version), 'native-nightly-assets', signing, {});
    } else {
        await rehearse(directory, commit, signing, builder);
    }
} finally {
    await rm(directory, { recursive: true, force: true, maxRetries: 3 });
}
