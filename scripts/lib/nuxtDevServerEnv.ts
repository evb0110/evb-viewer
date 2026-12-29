import { createHash } from 'node:crypto';
import { lstatSync, mkdirSync, readlinkSync, realpathSync, rmSync, symlinkSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { isErrnoException } from '@contracts/runtimeGuards';
import { projectRoot } from '@scripts/lib/projectRoot';

export const NUXT_BUILD_DIR_ENV = 'EVB_NUXT_BUILD_DIR';
export const NUXT_OUTPUT_DIR_ENV = 'EVB_NUXT_OUTPUT_DIR';
export const NUXT_VITE_CACHE_DIR_ENV = 'EVB_NUXT_VITE_CACHE_DIR';

function normalizeOptionalPath(value: string | undefined) {
    const normalized = value?.trim();
    if (!normalized) {
        return undefined;
    }
    return normalized;
}

function validateSessionName(name: string) {
    if (!name || name === '.' || name === '..') {
        throw new Error('Session name must not be empty, "." or ".."');
    }
    if (name.includes('/') || name.includes('\\') || name.includes('..') || isAbsolute(name)) {
        throw new Error('Session name must not contain path separators or traversal segments');
    }
    return name;
}

export function resolveNuxtDevServerArtifactDirs(env: NodeJS.ProcessEnv = process.env, sessionName = 'default') {
    const explicitBuildDir = normalizeOptionalPath(env[NUXT_BUILD_DIR_ENV]);
    const explicitOutputDir = normalizeOptionalPath(env[NUXT_OUTPUT_DIR_ENV]);
    const explicitViteCacheDir = normalizeOptionalPath(env[NUXT_VITE_CACHE_DIR_ENV]);
    if (sessionName === 'default' && !explicitBuildDir && !explicitOutputDir && !explicitViteCacheDir) {
        return null;
    }

    const artifactsDir = join(projectRoot, '.devkit', 'sessions', validateSessionName(sessionName));
    return {
        buildDir: explicitBuildDir ?? join(artifactsDir, 'nuxt-build'),
        outputDir: explicitOutputDir ?? join(artifactsDir, 'nuxt-output'),
        viteCacheDir: explicitViteCacheDir ?? join(artifactsDir, 'vite-cache'),
    };
}

const UNIX_SOCKET_PATH_MAX_BYTES = 104;
const NITRO_WORKER_SOCKET_NAME_MAX = 'nitro-worker-9999999-999-999-99999.sock';
const SHORT_TEMP_ALIAS_ROOT = '/tmp';

// A short name for the caller's temp directory: this user's symlink in /tmp,
// named after the directory so every launch from it reuses one link. Files
// created through it land in the caller's directory.
function aliasShortTempDir(tempDir: string) {
    mkdirSync(tempDir, { recursive: true });
    const target = realpathSync(tempDir);
    const uid = process.getuid?.();
    const alias = join(
        SHORT_TEMP_ALIAS_ROOT,
        `evb-viewer-tmp-${String(uid)}-${createHash('sha256').update(target).digest('hex').slice(0, 12)}`,
    );
    const reuseExisting = () => {
        const existing = lstatSync(alias, { throwIfNoEntry: false });
        if (!existing) {
            return false;
        }
        if (existing.uid !== uid) {
            throw new Error(`${alias} belongs to another user; set a shorter TMPDIR`);
        }
        if (existing.isSymbolicLink() && readlinkSync(alias) === target) {
            return true;
        }
        rmSync(alias);
        return false;
    };
    if (reuseExisting()) {
        return alias;
    }
    try {
        symlinkSync(target, alias);
    } catch (error) {
        // A concurrent launch from the same directory made the same link.
        if (!isErrnoException(error) || error.code !== 'EEXIST' || !reuseExisting()) {
            throw error;
        }
    }
    return alias;
}

export function buildNuxtDevServerEnv(
    env: NodeJS.ProcessEnv,
    port: number,
    sessionName = 'default',
    platform: NodeJS.Platform = process.platform,
) {
    const launchEnv: NodeJS.ProcessEnv = {};
    for (const [key, value] of Object.entries(env)) {
        if (key === 'VITEST' || key.startsWith('VITEST_')) {
            continue;
        }
        launchEnv[key] = value;
    }

    // Outside Linux and Windows, Nitro's dev worker listens on a Unix socket
    // named nitro-worker-<pid>-<thread>-<id>-<rand>.sock inside os.tmpdir().
    // A task temp directory deep in a worktree overflows the 104-byte
    // sun_path limit and the server dies with listen EINVAL, so Nuxt gets a
    // short alias of the same directory. os.tmpdir() takes the first
    // non-empty of TMPDIR, TMP and TEMP.
    const tempDir = [launchEnv.TMPDIR, launchEnv.TMP, launchEnv.TEMP].find(Boolean);
    if (
        platform !== 'linux' &&
        platform !== 'win32' &&
        tempDir &&
        Buffer.byteLength(join(tempDir, NITRO_WORKER_SOCKET_NAME_MAX)) >= UNIX_SOCKET_PATH_MAX_BYTES
    ) {
        launchEnv.TMPDIR = aliasShortTempDir(tempDir);
    }

    const artifactDirs = resolveNuxtDevServerArtifactDirs(env, sessionName);
    return {
        ...launchEnv,
        NODE_ENV: 'development',
        PORT: String(port),
        HOST: '127.0.0.1',
        NUXT_IGNORE_LOCK: env.NUXT_IGNORE_LOCK ?? '1',
        ...(artifactDirs
            ? {
                  [NUXT_BUILD_DIR_ENV]: artifactDirs.buildDir,
                  [NUXT_OUTPUT_DIR_ENV]: artifactDirs.outputDir,
                  [NUXT_VITE_CACHE_DIR_ENV]: artifactDirs.viteCacheDir,
              }
            : {}),
    };
}
