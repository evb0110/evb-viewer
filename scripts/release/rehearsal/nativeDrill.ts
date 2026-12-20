/** Run only on a disposable hosted runner. No release token, upload, tag, or publication path. */
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, rm } from 'node:fs/promises';
import { join } from 'node:path';
import * as v from 'valibot';
import { requireSigningRunner } from './hostedRunner';
import { hostRelease, verifyHostRelease } from './nativeMatrix';
import { startPrivateUpdateFeed } from './privateUpdateFeed';

const platform = v.parse(v.picklist(['darwin', 'linux', 'win32']), process.platform);
const arch = v.parse(v.picklist(['x64', 'arm64']), process.arch);
const target = { platform, arch };
const runner = {
    darwin: { os: 'macOS', platform: 'mac' },
    linux: { os: 'Linux', platform: 'linux' },
    win32: { os: 'Windows', platform: 'win' },
} as const satisfies Readonly<Record<typeof platform, { readonly os: string; readonly platform: string }>>;

function validateCheckout() {
    const sha = requireSigningRunner(process.env, runner[platform].os);
    const actual = execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
    if (
        actual !== sha ||
        process.env.EVB_RELEASE_TARGET_PLATFORM !== runner[platform].platform ||
        process.env.EVB_RELEASE_TARGET_ARCH !== arch
    ) {
        throw new Error('The private drill checkout or host differs from the release matrix');
    }
    // Fix the release date before the first build. All legs use the same day, even across midnight.
    return execFileSync('git', ['show', '-s', '--format=%cs', 'HEAD'], { encoding: 'utf8' }).trim().replaceAll('-', '');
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

async function run(script: string, args: string[], env: NodeJS.ProcessEnv) {
    // Keep the HTTPS feed responsive during child processes. Package tools
    // can echo signing arguments on failure, so never forward their output.
    const child = spawn(process.execPath, ['desktop/scripts/' + script, ...args], {
        env,
        stdio: 'ignore',
        windowsHide: true,
    });
    const [status, signal] = await once(child, 'close');
    if (status !== 0) {
        throw new Error('Private native drill failed in ' + script + ' (' + String(status ?? signal) + ')');
    }
}

async function rehearse(directory: string, date: string, signing: NodeJS.ProcessEnv) {
    const builds = [2, 3].map((slot) => {
        const version = '0.0.1-nightly.' + date + '.' + slot;
        const out = join(directory, version);
        return { version, tag: 'v' + version, bin: out + '-bin', out, installers: join(out, 'installers') };
    });
    const feed = await startPrivateUpdateFeed({
        workDir: join(directory, 'feed'),
        releases: [],
        policy: { activeNightlyTag: null },
        deferred: new Map(builds.map(({ tag, installers }) => [tag, () => hostRelease(target, tag, installers)])),
    });
    try {
        for (const { version, tag, bin, out, installers } of builds) {
            const args = ['--identity', 'rehearsal', '--version', version, '--bin', bin];
            console.log('Building private native payload', tag);
            await run('build-payload.mjs', args, {
                ...process.env,
                EVB_REHEARSAL_ORIGIN: feed.httpsOrigin,
                EVB_REHEARSAL_CA_DER: feed.tls.caDerPath,
            });
            console.log('Packaging private native payload', tag);
            await run('package.mjs', [...args, '--out', out], { ...process.env, ...signing });
            const delivered = await verifyHostRelease(feed, target, tag, installers);
            console.log(JSON.stringify({ target, tag, delivered }));
        }
    } finally {
        await feed.close();
    }
}

const date = validateCheckout();
const signing = takeSigningEnvironment();
const temp = v.parse(v.pipe(v.string(), v.nonEmpty()), process.env.RUNNER_TEMP);
const directory = await mkdtemp(join(temp, 'evb-native-drill-'));
try {
    await rehearse(directory, date, signing);
} finally {
    await rm(directory, { recursive: true, force: true, maxRetries: 3 });
}
