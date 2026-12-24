import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { getCargoRustcLauncher } from './cargo-rustc-launcher.mjs';

// The environment values the viewer build reads. nuxt.config.ts and the build
// scripts take their values from readBuildEnvironment, and the release build
// receipt fingerprints this snapshot, Nuxt overrides and the shared Cargo
// configuration collector. A new named build read adds its name here.

// Compiled into a bundle as a value: the receipt records a digest of each.
export const BUILD_SECRET_ENVIRONMENT_KEYS = Object.freeze(['SENTRY_ANDROID_DSN', 'SENTRY_BROWSER_DSN', 'SENTRY_DESKTOP_DSN']);

// Tested for presence only: the token's value is not compiled in, so the receipt
// records whether it is set.
export const BUILD_PRESENCE_ENVIRONMENT_KEYS = Object.freeze(['SENTRY_AUTH_TOKEN']);

/** @param {NodeJS.ProcessEnv} [env] */
export function readBuildEnvironment(env = process.env) {
    return {
        // nuxt.config.ts
        EVB_ANDROID_BUILD: env.EVB_ANDROID_BUILD,
        EVB_APP_VERSION: env.EVB_APP_VERSION,
        EVB_BROWSER_EXTENSION_BUILD: env.EVB_BROWSER_EXTENSION_BUILD,
        EVB_DESKTOP_ONLY_BUILD: env.EVB_DESKTOP_ONLY_BUILD,
        EVB_NOINDEX: env.EVB_NOINDEX,
        EVB_NUXT_BUILD_DIR: env.EVB_NUXT_BUILD_DIR,
        EVB_NUXT_COMPATIBILITY_VERSION: env.EVB_NUXT_COMPATIBILITY_VERSION,
        EVB_NUXT_OUTPUT_DIR: env.EVB_NUXT_OUTPUT_DIR,
        EVB_NUXT_VITE_CACHE_DIR: env.EVB_NUXT_VITE_CACHE_DIR,
        EVB_SENTRY_ENVIRONMENT: env.EVB_SENTRY_ENVIRONMENT,
        NODE_ENV: env.NODE_ENV,
        NOW_BUILDER: env.NOW_BUILDER,
        NUXT_PUBLIC_ANALYTICS_ENABLED: env.NUXT_PUBLIC_ANALYTICS_ENABLED,
        NUXT_PUBLIC_ANALYTICS_ENDPOINT: env.NUXT_PUBLIC_ANALYTICS_ENDPOINT,
        NUXT_PUBLIC_ANALYTICS_WEBSITE_ID: env.NUXT_PUBLIC_ANALYTICS_WEBSITE_ID,
        NUXT_PUBLIC_LANDING_URL: env.NUXT_PUBLIC_LANDING_URL,
        NUXT_PUBLIC_SITE_URL: env.NUXT_PUBLIC_SITE_URL,
        SENTRY_ANDROID_DSN: env.SENTRY_ANDROID_DSN,
        SENTRY_AUTH_TOKEN: env.SENTRY_AUTH_TOKEN,
        SENTRY_BROWSER_DSN: env.SENTRY_BROWSER_DSN,
        VERCEL: env.VERCEL,
        VERCEL_ENV: env.VERCEL_ENV,
        VERCEL_GIT_COMMIT_SHA: env.VERCEL_GIT_COMMIT_SHA,
        // scripts/build-electron.mjs
        EVB_ELECTRON_SOURCEMAP: env.EVB_ELECTRON_SOURCEMAP,
        EVB_RELEASE_TARGET_ARCH: env.EVB_RELEASE_TARGET_ARCH,
        GITHUB_SHA: env.GITHUB_SHA,
        SENTRY_DESKTOP_DSN: env.SENTRY_DESKTOP_DSN,
        // Native target selection. Compiler inputs belong to this shared collector.
        EVB_NATIVE_TARGET_ARCH: env.EVB_NATIVE_TARGET_ARCH,
        EVB_NATIVE_TARGET_PLATFORM: env.EVB_NATIVE_TARGET_PLATFORM,
        // Read by the release workflow and the package managers rather than by these scripts.
        EVB_RELEASE_TARGET_DIST: env.EVB_RELEASE_TARGET_DIST,
        EVB_RELEASE_TARGET_PLATFORM: env.EVB_RELEASE_TARGET_PLATFORM,
        TARGET_ARCH: env.TARGET_ARCH,
        npm_config_arch: env.npm_config_arch,
    };
}

// Keep in sync with SCAN_CLEANUP_GIT_SHA_HEX_PATTERN in packages/scan-cleanup/core/provenanceStamp.ts.
const GIT_SHA_PATTERN = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/u;

/**
 * Checks whether the sole dirty file in the checkout is a release version stamp
 * on `package.json` (e.g. `release.yml` setting `package.json`'s `version` from
 * the release tag before building).
 * @param {string[]} statusLines
 * @param {{cwd?: string, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore']}} gitOptions
 */
function isVersionOnlyPackageJsonDirty(statusLines, gitOptions) {
    if (statusLines.length !== 1 || !/^(?:M | M|MM) package\.json$/u.test(statusLines[0] ?? '')) {
        return false;
    }
    try {
        const repoRoot = execFileSync('git', ['rev-parse', '--show-toplevel'], gitOptions).trim();
        const committed = JSON.parse(execFileSync('git', ['show', 'HEAD:package.json'], gitOptions));
        const working = JSON.parse(readFileSync(path.join(repoRoot, 'package.json'), 'utf8'));
        if (
            !committed ||
            typeof committed !== 'object' ||
            Array.isArray(committed) ||
            !working ||
            typeof working !== 'object' ||
            Array.isArray(working)
        ) {
            return false;
        }
        if (typeof working.version !== 'string' || working.version.length === 0) {
            return false;
        }
        return isDeepStrictEqual({ ...committed, version: working.version }, working);
    } catch {
        return false;
    }
}

/**
 * The source revision a build embeds for provenance: HEAD of a clean checkout
 * (or one differing only in `package.json`'s release version stamp), the CI or
 * Vercel commit where git is unavailable, otherwise none.
 * @param {ReturnType<typeof readBuildEnvironment>} buildEnv
 * @param {{cwd?: string}} [options]
 */
export function resolveBuildGitSha(buildEnv, { cwd } = {}) {
    const gitOptions = {
        ...(cwd ? { cwd } : {}),
        encoding: /** @type {const} */ ('utf8'),
        stdio: /** @type {['ignore', 'pipe', 'ignore']} */ (['ignore', 'pipe', 'ignore']),
    };
    let statusOutput;
    try {
        statusOutput = execFileSync('git', ['status', '--porcelain'], gitOptions);
    } catch {
        const ciSha = (buildEnv.GITHUB_SHA || buildEnv.VERCEL_GIT_COMMIT_SHA || '').trim().toLowerCase();
        return GIT_SHA_PATTERN.test(ciSha) ? ciSha : null;
    }
    const statusLines = statusOutput.split(/\r?\n/u).filter((line) => line.length > 0);
    if (statusLines.length > 0 && !isVersionOnlyPackageJsonDirty(statusLines, gitOptions)) {
        return null;
    }
    try {
        const sha = execFileSync('git', ['rev-parse', '--verify', 'HEAD'], gitOptions).trim().toLowerCase();
        return GIT_SHA_PATTERN.test(sha) ? sha : null;
    } catch {
        return null;
    }
}

/**
 * Returns a deterministic per-release/per-commit salt for Vite chunk hashes.
 * Vite's `vite:build-import-analysis` rewrites `__VITE_PRELOAD__` dependency
 * maps during `generateBundle` after Rolldown has finalized chunk filenames, so
 * salting chunk hashes isolates immutable `_nuxt/*` cohorts across releases.
 * @param {{appVersion: string, buildGitSha: string | null}} options
 */
export function resolveBuildChunkHashSalt({ appVersion, buildGitSha }) {
    const normalizedVersion = appVersion.trim();
    const normalizedSha = buildGitSha?.trim().toLowerCase() ?? '';
    return normalizedSha ? `${normalizedVersion}:${normalizedSha}` : normalizedVersion;
}

/** @param {ReturnType<typeof readBuildEnvironment>} buildEnv */
export function isVercelBuildOutput(buildEnv) {
    return buildEnv.VERCEL === '1' || buildEnv.NOW_BUILDER === '1';
}

/** @param {ReturnType<typeof readBuildEnvironment>} buildEnv */
export function nuxtOutputDirectory(buildEnv) {
    return isVercelBuildOutput(buildEnv) ? '.vercel/output' : buildEnv.EVB_NUXT_OUTPUT_DIR?.trim() || 'nuxt-output';
}

/** @param {NodeJS.ProcessEnv} env */
export function getCargoFingerprintEnvironment(env) {
    const exactKeys = new Set([
        'AR',
        'CC',
        'CFLAGS',
        'CXX',
        'CXXFLAGS',
        'LDFLAGS',
        'MACOSX_DEPLOYMENT_TARGET',
        'PKG_CONFIG_PATH',
        'SDKROOT',
    ]);
    const prefixes = ['AR_', 'CARGO_', 'EVB_CARGO_', 'CC_', 'CFLAGS_', 'CXX_', 'CXXFLAGS_', 'LDFLAGS_', 'OPENSSL_', 'PKG_CONFIG_', 'RUST'];
    // EVB_CARGO_NODE is only the host Node executable path used to launch the
    // rustc wrapper script (which varies between hostedtoolcache and toolchain-v1
    // cache hits) and is not a compiler input.
    // CARGO_BUILD_JOBS and RUST_TEST_THREADS only limit parallelism. agent-env
    // sets them to each job's worker count, so keying on them rebuilt identical
    // sources whenever the count changed.
    const ignoredKeys = new Set(['EVB_CARGO_NODE', 'CARGO_BUILD_JOBS', 'RUST_TEST_THREADS']);
    // Fingerprinted builds use the release profile, which reads neither of these.
    const ignoredPrefixes = ['CARGO_PROFILE_DEV_', 'CARGO_PROFILE_TEST_'];
    // Cargo's release profile defaults to incremental=false, so CARGO_INCREMENTAL=0
    // (exported by Swatinem/rust-cache on CI cache misses) is a no-op unless
    // release incremental compilation is explicitly configured.
    const ignoreDefaultNoIncremental = !env.CARGO_PROFILE_RELEASE_INCREMENTAL;
    return Object.fromEntries(
        Object.entries(env)
            .filter(([key, value]) => {
                if (ignoredKeys.has(key) || ignoredPrefixes.some((prefix) => key.startsWith(prefix))) {
                    return false;
                }
                // getCargoBuildEnvironment treats an empty wrapper as unset.
                if (key === 'RUSTC_WRAPPER' && !value) {
                    return false;
                }
                if (ignoreDefaultNoIncremental && key === 'CARGO_INCREMENTAL' && value === '0') {
                    return false;
                }
                return exactKeys.has(key) || prefixes.some((prefix) => key.startsWith(prefix));
            })
            .sort(([left], [right]) => left.localeCompare(right, 'en')),
    );
}

// Both native and release receipts use the same optional Cargo configuration.
/** @param {{env?: NodeJS.ProcessEnv, projectRoot: string}} options */
export function getCargoConfigurationInputs({ env = process.env, projectRoot }) {
    const cargoHome = getCargoHome(env, projectRoot);
    return [
        path.join(projectRoot, '.cargo', 'config'),
        path.join(projectRoot, '.cargo', 'config.toml'),
        path.join(projectRoot, 'rust-toolchain.toml'),
        path.join(cargoHome, 'config'),
        path.join(cargoHome, 'config.toml'),
    ].filter((inputPath) => existsSync(inputPath));
}

/** @param {NodeJS.ProcessEnv} env @param {string} projectRoot */
function getCargoHome(env, projectRoot) {
    return env.CARGO_HOME ? path.resolve(projectRoot, env.CARGO_HOME) : path.join(homedir(), '.cargo');
}

/** @param {NodeJS.ProcessEnv} env @param {string} projectRoot */
function getRustupHome(env, projectRoot) {
    return env.RUSTUP_HOME ? path.resolve(projectRoot, env.RUSTUP_HOME) : path.join(homedir(), '.rustup');
}

/**
 * @typedef {(
 *   command: string,
 *   args: string[],
 *   options: {cwd?: string, encoding: BufferEncoding, env?: NodeJS.ProcessEnv},
 * ) => {status: number | null; stdout: string} | undefined} TRunCommand
 */

/** @type {Map<string, string[]>} */
const rustSourceRemaps = new Map();

/** @param {string} projectRoot @returns {string | null} */
function readPinnedRustToolchainChannel(projectRoot) {
    for (const candidate of [path.join(projectRoot, 'rust-toolchain.toml'), path.join(projectRoot, 'native', 'rust-toolchain.toml')]) {
        if (!existsSync(candidate)) {
            continue;
        }
        try {
            const match = /^\s*channel\s*=\s*"([^"]+)"/mu.exec(readFileSync(candidate, 'utf8'));
            if (match?.[1]) {
                return match[1];
            }
        } catch {
            // Fall through to rustc lookup if the toolchain file is unreadable.
        }
    }
    return null;
}

/**
 * Returns whether the active toolchain's `rust-src` directory exists under
 * `RUSTUP_HOME`. With `profile = "minimal"` (used on CI), `rust-src` is absent
 * and `rustc` already emits `/rustc/<commit>`, so skipping `rustc` here avoids
 * triggering a cold `rustup` toolchain download on WASM cache hits.
 * @param {NodeJS.ProcessEnv} env
 * @param {string} projectRoot
 * @returns {boolean}
 */
function hasInstalledRustSrc(env, projectRoot) {
    const pinnedChannel = env.RUSTUP_TOOLCHAIN?.trim() || readPinnedRustToolchainChannel(projectRoot);
    if (pinnedChannel && path.isAbsolute(pinnedChannel)) {
        return existsSync(path.join(pinnedChannel, 'lib', 'rustlib', 'src', 'rust'));
    }
    const toolchainsDir = path.join(getRustupHome(env, projectRoot), 'toolchains');
    if (!existsSync(toolchainsDir)) {
        return false;
    }
    let entries;
    try {
        entries = readdirSync(toolchainsDir);
    } catch {
        return false;
    }
    const matching = pinnedChannel ? entries.filter((entry) => entry === pinnedChannel || entry.startsWith(`${pinnedChannel}-`)) : entries;
    return matching.some((entry) => existsSync(path.join(toolchainsDir, entry, 'lib', 'rustlib', 'src', 'rust')));
}

/**
 * With the rust-src component installed, rustc names standard library files by
 * their path in the toolchain, which carries the host triple; without it, by
 * /rustc/<commit>. Mapping the installed source back to /rustc/<commit> gives
 * every host the same paths. A later remap wins, so this one follows rustup's.
 * @param {NodeJS.ProcessEnv} env @param {string} projectRoot @param {TRunCommand} runCommand
 */
function getRustSourceRemap(env, projectRoot, runCommand) {
    const key = JSON.stringify([projectRoot, env.RUSTC, getRustupHome(env, projectRoot), env.RUSTUP_TOOLCHAIN]);
    const cached = runCommand === spawnSync ? rustSourceRemaps.get(key) : undefined;
    if (cached) {
        return cached;
    }
    if (runCommand === spawnSync && !env.RUSTC && !hasInstalledRustSrc(env, projectRoot)) {
        rustSourceRemaps.set(key, []);
        return [];
    }
    const run = (/** @type {string[]} */ args) =>
        runCommand(env.RUSTC || 'rustc', args, {
            cwd: projectRoot,
            encoding: 'utf8',
            env,
        });
    const sysroot = run(['--print', 'sysroot']);
    const version = run(['-vV']);
    const commit = version?.status === 0 ? /^commit-hash: ([0-9a-f]{40})$/mu.exec(version.stdout)?.[1] : undefined;
    const remap =
        sysroot?.status === 0 && sysroot.stdout.trim() && commit
            ? [`--remap-path-prefix=${path.join(sysroot.stdout.trim(), 'lib', 'rustlib', 'src', 'rust')}=/rustc/${commit}`]
            : [];
    if (runCommand === spawnSync) {
        rustSourceRemaps.set(key, remap);
    }
    return remap;
}

/**
 * Build-owned arguments, kept separate from Cargo's flag resolution.
 * @param {{env?: NodeJS.ProcessEnv, extraRustflags?: string[], projectRoot: string, runCommand?: TRunCommand}} options
 * @returns {string[]}
 */
export function getCargoRustflags({ env = process.env, extraRustflags = [], projectRoot, runCommand = spawnSync }) {
    return [
        `--remap-path-prefix=${getCargoHome(env, projectRoot)}=/cargo-home`,
        `--remap-path-prefix=${getRustupHome(env, projectRoot)}=/rustup-home`,
        ...getRustSourceRemap(env, projectRoot, runCommand),
        `--remap-path-prefix=${projectRoot}=/evb-viewer`,
        ...extraRustflags,
    ];
}

/**
 * @param {{
 *   env?: NodeJS.ProcessEnv;
 *   platform?: NodeJS.Platform;
 *   extraRustflags?: string[];
 *   projectRoot: string;
 *   runCommand?: TRunCommand;
 * }} options
 */
export function getCargoBuildEnvironment({
    env = process.env,
    platform = process.platform,
    extraRustflags = [],
    projectRoot,
    runCommand = spawnSync,
}) {
    const isCi = Boolean(env.CI && env.CI !== '0' && env.CI !== 'false');
    const sccacheEnabled = env.EVB_RUST_SCCACHE !== '0' && (!isCi || env.EVB_RUST_SCCACHE === '1');
    const probe = !env.RUSTC_WRAPPER && sccacheEnabled ? runCommand('sccache', ['--version'], { encoding: 'utf8', env }) : null;
    const inner = env.RUSTC_WRAPPER || (probe?.status === 0 ? 'sccache' : '');
    return {
        env: {
            ...env,
            RUSTC_WRAPPER:
                platform === 'win32'
                    ? getCargoRustcLauncher(projectRoot, env)
                    : path.join(projectRoot, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
            EVB_CARGO_NODE: process.execPath,
            EVB_CARGO_WRAPPER_SCRIPT: path.join(projectRoot, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
            EVB_CARGO_INNER_WRAPPER: inner,
            EVB_CARGO_RUSTFLAGS: JSON.stringify(
                getCargoRustflags({
                    env,
                    projectRoot,
                    runCommand,
                }),
            ),
            EVB_CARGO_APPLE_RUSTFLAGS: JSON.stringify(platform === 'darwin' ? ['-C', `link-arg=-Wl,-oso_prefix,${projectRoot}`] : []),
            EVB_CARGO_WASM_RUSTFLAGS: JSON.stringify(extraRustflags),
        },
        sccache: env.RUSTC_WRAPPER
            ? `configured (${inner})`
            : inner
              ? String(probe?.stdout).trim()
              : sccacheEnabled
                ? 'unavailable'
                : 'disabled',
    };
}
