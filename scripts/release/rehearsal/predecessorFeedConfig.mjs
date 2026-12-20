#!/usr/bin/env node
/**
 * Configuration-only predecessor route for the U3 installer rehearsal (docs/gpui-migration.md 13.1, 13.2).
 *
 * Packaged `electron/updates.ts` ignores the automation feed override, so a predecessor that updates from the
 * private feed is built from unmodified source at a chosen commit and only its built main bundle is changed: each
 * production update endpoint literal is replaced by the private loopback feed's equivalent. The build command is unsigned, with telemetry disabled.
 * The rewrite refuses any target that is not loopback, refuses to touch a git checkout, requires every endpoint to be
 * found exactly once and no production endpoint to survive, and records the exact delta with before and after hashes.
 *
 *   node scripts/release/rehearsal/predecessorFeedConfig.mjs rewrite --dist <export>/dist-electron --origin http://127.0.0.1:47311 --delta <file>
 *   node scripts/release/rehearsal/predecessorFeedConfig.mjs verify-asar --asar <app.asar> --delta <file>
 *   node scripts/release/rehearsal/predecessorFeedConfig.mjs build --sha <commit> --version <x.y.z> --origin <origin> --target <win-x64|win-arm64|mac-arm64> --work-dir <dir>
 */
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, statSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import {
    DEFAULT_NIGHTLY_UPDATES_MIRROR_METADATA_URL,
    DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL,
    DEFAULT_UPDATES_MIRROR_METADATA_URL,
    DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL,
} from '../../../packages/contracts/updateMirrorDefaults.mjs';

export const DELTA_SCHEMA = 1;
const PRODUCTION_LANDING_LATEST = 'https://evb-viewer.com/api/releases/latest';
const PRODUCTION_GITHUB_DOWNLOAD = 'https://github.com/evb0110/evb-viewer/releases/download';
/** `updates.ts` builds the GitHub base from two constants; minified, it stays a template literal. */
const GITHUB_DOWNLOAD_TEMPLATE = /`https:\/\/github\.com\/\$\{([A-Za-z_$][\w$]*)\}\/\$\{([A-Za-z_$][\w$]*)\}\/releases\/download`/gu;
const deltaSchema = v.object({
    schema: v.literal(DELTA_SCHEMA),
    origin: v.string(),
    files: v.pipe(v.array(v.object({ file: v.string(), after: v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/u)) })), v.minLength(1)),
});

/**
 * Every production update endpoint a packaged Electron client compiles in, with the private feed path that replaces it.
 * Paths match scripts/release/rehearsal/privateUpdateFeed.ts and desktop/updater's `Endpoints::loopback`.
 * `required: false` marks a value the bundle may tree-shake.
 *
 * @type {ReadonlyArray<{ key: string, production: string, path: string, required: boolean }>}
 */
export const PREDECESSOR_ENDPOINTS = Object.freeze([
    { key: 'landingLatest', production: PRODUCTION_LANDING_LATEST, path: '/landing/api/releases/latest', required: true },
    { key: 'githubDownload', production: PRODUCTION_GITHUB_DOWNLOAD, path: '/gh/evb0110/evb-viewer/releases/download', required: true },
    { key: 'stableMirrorMetadata', production: DEFAULT_UPDATES_MIRROR_METADATA_URL, path: '/mirror/channels/stable.json', required: false },
    { key: 'stableMirrorReleases', production: DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL, path: '/mirror/releases', required: true },
    {
        key: 'nightlyMirrorMetadata',
        production: DEFAULT_NIGHTLY_UPDATES_MIRROR_METADATA_URL,
        path: '/mirror/nightly/channels/nightly.json',
        required: false,
    },
    {
        key: 'nightlyMirrorReleases',
        production: DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL,
        path: '/mirror/nightly/releases',
        required: true,
    },
]);

/** Hosts whose presence after a rewrite means a production update route survived. */
const PRODUCTION_UPDATE_MARKERS = Object.freeze([
    PRODUCTION_LANDING_LATEST,
    PRODUCTION_GITHUB_DOWNLOAD,
    new URL(DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL).host,
    'mss-backend.storage.yandexcloud.net',
]);

/** @param {string} value */
export function parseLoopbackOrigin(value) {
    const url = new URL(value);
    if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || !Number(url.port)) {
        throw new Error(`The predecessor feed must be a loopback origin with an explicit port, got ${value}`);
    }
    if (url.pathname !== '/' || url.search || url.hash || url.username || url.password) {
        throw new Error(`The predecessor feed origin must have no path, query or credentials: ${value}`);
    }
    return url.origin;
}

/** @param {string} origin */
export function predecessorReplacements(origin) {
    const base = parseLoopbackOrigin(origin);
    return PREDECESSOR_ENDPOINTS.map((endpoint) => ({ ...endpoint, replacement: `${base}${endpoint.path}` }));
}

/** @param {Buffer | string} bytes */
function sha256(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

/** @param {string} text @param {number} index @param {number} length */
function context(text, index, length) {
    return text.slice(Math.max(0, index - 48), index + length + 16);
}

/**
 * Rewrites one bundle text. Pure: returns the new text and each replacement made.
 *
 * @param {string} text
 * @param {ReturnType<typeof predecessorReplacements>} replacements
 */
export function rewriteBundleText(text, replacements) {
    /** @type {Array<{ key: string, from: string, to: string, offset: number, context: string }>} */
    const made = [];
    let next = text;
    for (const { key, production, replacement } of replacements) {
        if (key === 'githubDownload') {
            next = next.replace(GITHUB_DOWNLOAD_TEMPLATE, (match, owner, repo, offset) => {
                // Only the template whose two identifiers are bound to the repository's owner and name.
                /** @param {string} name @param {string} value */
                const bound = (name, value) => new RegExp(`(?:^|[,;{\\s(])${name.replace(/\$/gu, '\\$')}="${value}"`, 'u').test(next);
                if (!bound(owner, 'evb0110') || !bound(repo, 'evb-viewer')) {
                    return match;
                }
                made.push({ key, from: match, to: JSON.stringify(replacement), offset, context: context(next, offset, match.length) });
                return JSON.stringify(replacement);
            });
        }
        for (const quote of ['"', "'", '`']) {
            const literal = `${quote}${production}${quote}`;
            let index = next.indexOf(literal);
            while (index !== -1) {
                made.push({
                    key,
                    from: literal,
                    to: `${quote}${replacement}${quote}`,
                    offset: index,
                    context: context(next, index, literal.length),
                });
                next = `${next.slice(0, index)}${quote}${replacement}${quote}${next.slice(index + literal.length)}`;
                index = next.indexOf(literal, index + replacement.length + 2);
            }
        }
    }
    return { text: next, made };
}

/** @param {string} dir @returns {string[]} */
function listBundleFiles(dir) {
    return readdirSync(dir, { recursive: true, withFileTypes: true })
        .filter((entry) => entry.isFile() && /\.(?:c|m)?js$/u.test(entry.name))
        .map((entry) => join(entry.parentPath, entry.name))
        .sort();
}

/** @param {string} start */
function insideGitCheckout(start) {
    for (let dir = resolve(start); ; dir = dirname(dir)) {
        if (existsSync(join(dir, '.git'))) {
            return dir;
        }
        if (dirname(dir) === dir) {
            return null;
        }
    }
}

/** @param {string} text */
export function productionMarkersIn(text) {
    const leftovers = PRODUCTION_UPDATE_MARKERS.filter((marker) => text.includes(marker));
    if (text.match(GITHUB_DOWNLOAD_TEMPLATE)) {
        leftovers.push('GitHub download template');
    }
    return leftovers;
}

/**
 * Rewrites a built `dist-electron` in place. The directory must be an isolated source export, never a checkout.
 *
 * @param {{ dist: string, origin: string }} options
 */
export function rewriteDistElectron({ dist, origin }) {
    dist = realpathSync(dist);
    if (basename(dist) !== 'dist-electron') {
        throw new Error('Expected a dist-electron directory');
    }
    const checkout = insideGitCheckout(dist);
    if (checkout) {
        throw new Error(`Refusing to rewrite ${dist}: it is inside the git checkout ${checkout}. Export the source first (git archive).`);
    }
    const replacements = predecessorReplacements(origin);
    /** @type {Array<{ file: string, before: string, after: string, replacements: ReturnType<typeof rewriteBundleText>['made'] }>} */
    const files = [];
    /** @type {Map<string, number>} */
    const counts = new Map(replacements.map(({ key }) => [key, 0]));
    const pending = new Map();
    for (const path of listBundleFiles(dist)) {
        const before = readFileSync(path, 'utf8');
        const { text, made } = rewriteBundleText(before, replacements);
        const leftovers = productionMarkersIn(text);
        if (leftovers.length > 0) {
            throw new Error(`${relative(dist, path)} still names production update endpoints after the rewrite: ${leftovers.join(', ')}`);
        }
        if (made.length === 0) {
            continue;
        }
        for (const { key } of made) {
            counts.set(key, (counts.get(key) ?? 0) + 1);
        }
        pending.set(path, text);
        files.push({ file: relative(dist, path).replaceAll('\\', '/'), before: sha256(before), after: sha256(text), replacements: made });
    }
    for (const { key, required } of replacements) {
        const count = counts.get(key) ?? 0;
        if (count > 1 || (required && count === 0)) {
            throw new Error(`Expected the ${key} endpoint exactly once in the bundle, found ${count}`);
        }
    }
    for (const [path, text] of pending) {
        writeFileSync(path, text);
    }
    return {
        schema: DELTA_SCHEMA,
        origin: parseLoopbackOrigin(origin),
        endpoints: replacements.map(({ key, production, replacement }) => ({ key, production, replacement, count: counts.get(key) ?? 0 })),
        files,
    };
}

/**
 * Checks a packaged app.asar against a recorded delta: every rewritten file carries the recorded hash and no
 * bundle file names a production update endpoint.
 *
 * @param {{ asar: string, delta: { files: Array<{ file: string, after: string }> } }} options
 */
export async function verifyPackagedAsar({ asar, delta }) {
    const { extractFile, listPackage } = await import('@electron/asar');
    const entries = listPackage(asar, { isPack: false }).map((entry) => entry.replaceAll('\\', '/').replace(/^\//u, ''));
    const problems = [];
    for (const { file, after } of delta.files) {
        const entry = `dist-electron/${file}`;
        if (!entries.includes(entry)) {
            problems.push(`${entry} is missing from the package`);
            continue;
        }
        const actual = sha256(extractFile(asar, entry));
        if (actual !== after) {
            problems.push(`${entry} is ${actual}, the delta recorded ${after}`);
        }
    }
    for (const entry of entries.filter((name) => name.startsWith('dist-electron/') && /\.(?:c|m)?js$/u.test(name))) {
        const leftovers = productionMarkersIn(extractFile(asar, entry).toString('utf8'));
        if (leftovers.length > 0) {
            problems.push(`${entry} names production update endpoints: ${leftovers.join(', ')}`);
        }
    }
    return { asar: basename(asar), checkedFiles: delta.files.length, problems };
}

const TARGETS = Object.freeze({
    'win-x64': { platform: '--win', arch: '--x64', asar: ['win-unpacked', 'resources', 'app.asar'] },
    'win-arm64': { platform: '--win', arch: '--arm64', asar: ['win-arm64-unpacked', 'resources', 'app.asar'] },
    'mac-arm64': { platform: '--mac', arch: '--arm64', asar: ['mac-arm64', 'EVB Viewer.app', 'Contents', 'Resources', 'app.asar'] },
});

/** @param {string} command @param {string[]} args @param {{ cwd: string, env?: NodeJS.ProcessEnv }} options */
function run(command, args, { cwd, env = process.env }) {
    const result = spawnSync(command, args, { cwd, env, stdio: 'inherit', shell: process.platform === 'win32' });
    if (result.status !== 0) {
        throw new Error(`${command} ${args.join(' ')} exited ${result.status ?? result.signal}`);
    }
}

/**
 * The whole route on the packaging host: export `sha`, install, build the desktop app at `version`, rewrite the main
 * bundle, package with the repository's electron-builder config (unsigned, `--publish never`), verify the package and
 * write `predecessor-delta.json` next to the installer.
 *
 * @param {{ sha: string, version: string, origin: string, target: keyof typeof TARGETS, workDir: string, repo: string }} options
 */
export function buildPredecessor({ sha, version, origin, target, workDir, repo }) {
    const spec = TARGETS[target];
    if (!spec) {
        throw new Error(`Unsupported predecessor target ${target}; Linux packages have no in-app updater (13.1).`);
    }
    if (!/^\d+\.\d+\.\d+(?:-nightly\.\d{8}\.\d+)?$/u.test(version)) {
        throw new Error(`Unsupported predecessor version ${version}`);
    }
    parseLoopbackOrigin(origin);
    const commit = execFileSync('git', ['-C', repo, 'rev-parse', '--verify', `${sha}^{commit}`], { encoding: 'utf8' }).trim();
    const source = join(workDir, 'source');
    const output = join(workDir, 'package');
    if (insideGitCheckout(workDir) || existsSync(output) || existsSync(source) || existsSync(join(workDir, 'source.tar'))) {
        throw new Error('Use a fresh work directory outside a checkout.');
    }
    mkdirSync(source, { recursive: true });
    const archive = join(workDir, 'source.tar');
    execFileSync('git', ['-C', repo, 'archive', '--format=tar', '--output', archive, commit]);
    execFileSync('tar', ['-xf', archive, '-C', source]);
    /** @type {NodeJS.ProcessEnv} */
    const env = {
        ...process.env,
        EVB_BUILD_GIT_SHA: commit,
        EVB_APP_VERSION: version,
        EVB_NATIVE_TARGET_PLATFORM: spec.platform.slice(2),
        EVB_NATIVE_TARGET_ARCH: spec.arch.slice(2),
    };
    for (const name of [
        'SENTRY_AUTH_TOKEN',
        'SENTRY_DESKTOP_DSN',
        'SENTRY_BROWSER_DSN',
        'SENTRY_ANDROID_DSN',
        'CSC_LINK',
        'CSC_KEY_PASSWORD',
        'WIN_CSC_LINK',
        'WIN_CSC_KEY_PASSWORD',
        'APPLE_API_KEY',
        'APPLE_API_KEY_ID',
        'APPLE_API_ISSUER',
    ]) {
        Reflect.deleteProperty(env, name);
    }
    env.CSC_IDENTITY_AUTO_DISCOVERY = 'false';
    run('pnpm', ['install', '--frozen-lockfile'], { cwd: source, env });
    run('pnpm', ['run', 'build:desktop'], { cwd: source, env });
    const delta = rewriteDistElectron({ dist: join(source, 'dist-electron'), origin });
    const builderArgs = [
        'exec',
        'electron-builder',
        '--publish',
        'never',
        spec.platform,
        spec.arch,
        `-c.extraMetadata.version=${version}`,
        `-c.directories.output=${output}`,
    ];
    run('pnpm', builderArgs, { cwd: source, env });
    const asarPath = join(output, ...spec.asar);
    return { commit, version, target, source, output, asarPath, builderArgs: builderArgs.slice(1), delta };
}

/** @param {string} dir */
function describeArtifacts(dir) {
    return readdirSync(dir, { withFileTypes: true })
        .filter((entry) => entry.isFile())
        .map((entry) => {
            const bytes = readFileSync(join(dir, entry.name));
            return {
                name: entry.name,
                size: statSync(join(dir, entry.name)).size,
                sha256: sha256(bytes),
                sha512: createHash('sha512').update(bytes).digest('base64'),
            };
        });
}

async function main() {
    const [command, ...rest] = process.argv.slice(2);
    const { values } = parseArgs({
        args: rest,
        options: {
            dist: { type: 'string' },
            origin: { type: 'string' },
            delta: { type: 'string' },
            asar: { type: 'string' },
            sha: { type: 'string' },
            version: { type: 'string' },
            target: { type: 'string' },
            'work-dir': { type: 'string' },
        },
    });
    const required = (/** @type {keyof typeof values} */ name) => {
        const value = values[name];
        if (typeof value !== 'string' || !value) {
            throw new Error(`--${name} is required for ${command}`);
        }
        return value;
    };
    if (command === 'rewrite') {
        if (existsSync(required('delta'))) {
            throw new Error('Use a fresh path for --delta');
        }
        const delta = rewriteDistElectron({ dist: required('dist'), origin: required('origin') });
        writeFileSync(required('delta'), `${JSON.stringify(delta, null, 2)}\n`, { flag: 'wx' });
        process.stdout.write(`${JSON.stringify({ files: delta.files.length, endpoints: delta.endpoints })}\n`);
        return;
    }
    if (command === 'verify-asar') {
        const raw = JSON.parse(readFileSync(required('delta'), 'utf8'));
        const delta = v.parse(
            v.union([
                deltaSchema,
                v.pipe(
                    v.object({ delta: deltaSchema }),
                    v.transform((value) => value.delta),
                ),
            ]),
            raw,
        );
        parseLoopbackOrigin(delta.origin);
        const report = await verifyPackagedAsar({ asar: required('asar'), delta });
        process.stdout.write(`${JSON.stringify(report)}\n`);
        process.exitCode = report.problems.length === 0 ? 0 : 1;
        return;
    }
    if (command === 'build') {
        const repo = fileURLToPath(new URL('../../../', import.meta.url));
        const workDir = resolve(required('work-dir'));
        const target = required('target');

        const result = buildPredecessor({
            sha: required('sha'),
            version: required('version'),
            origin: required('origin'),
            target: v.parse(v.picklist(['win-x64', 'win-arm64', 'mac-arm64']), target),
            workDir,
            repo,
        });
        const verification = await verifyPackagedAsar({ asar: result.asarPath, delta: result.delta });
        const record = { ...result, verification, artifacts: describeArtifacts(result.output) };
        writeFileSync(join(result.output, 'predecessor-delta.json'), `${JSON.stringify(record, null, 2)}\n`);
        process.stdout.write(`${JSON.stringify({ output: result.output, problems: verification.problems })}\n`);
        process.exitCode = verification.problems.length === 0 ? 0 : 1;
        return;
    }
    throw new Error('Usage: predecessorFeedConfig.mjs <rewrite|verify-asar|build> [options]');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    main().catch((error) => {
        process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
        process.exitCode = 1;
    });
}
