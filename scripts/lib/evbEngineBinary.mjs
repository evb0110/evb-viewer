import { existsSync } from 'node:fs';
import { join, resolve } from 'node:path';

const RUST_TARGET_BY_PLATFORM_ARCH = Object.freeze({
    'darwin-arm64': 'aarch64-apple-darwin',
    'darwin-x64': 'x86_64-apple-darwin',
    'linux-arm64': 'aarch64-unknown-linux-gnu',
    'linux-x64': 'x86_64-unknown-linux-gnu',
    'win32-arm64': 'aarch64-pc-windows-msvc',
    'win32-x64': 'x86_64-pc-windows-msvc',
});

/**
 * @param {string} repositoryRoot
 * @param {{
 *   env?: NodeJS.ProcessEnv,
 *   platform?: NodeJS.Platform,
 *   arch?: string,
 *   exists?: (path: string) => boolean,
 * }} [options]
 */
export function resolveEvbEngineBinary(repositoryRoot, options = {}) {
    const env = options.env ?? process.env;
    const platform = options.platform ?? process.platform;
    const arch = options.arch ?? process.arch;
    const pathExists = options.exists ?? existsSync;
    const override = env.EVB_ENGINE_PATH?.trim();
    if (override) {
        const resolved = resolve(override);
        return {
            binaryPath: pathExists(resolved) ? resolved : null,
            configuredPath: resolved,
            source: /** @type {'env'} */ ('env'),
            searchedPaths: [resolved],
        };
    }

    const platformArch = `${platform}-${arch}`;
    const binaryName = platform === 'win32' ? 'evb-engine.exe' : 'evb-engine';
    const rustTarget = /** @type {Record<string, string>} */ (RUST_TARGET_BY_PLATFORM_ARCH)[platformArch];
    const candidates = [
        join(repositoryRoot, 'resources', 'evb-engine', platformArch, 'bin', binaryName),
        join(repositoryRoot, '.tmp', 'evb-engine', platformArch, 'bin', binaryName),
        ...(rustTarget ? [join(repositoryRoot, 'native', 'target', rustTarget, 'release', binaryName)] : []),
        join(repositoryRoot, 'native', 'target', 'release', binaryName),
        ...(rustTarget ? [join(repositoryRoot, 'native', 'target', rustTarget, 'debug', binaryName)] : []),
        join(repositoryRoot, 'native', 'target', 'debug', binaryName),
    ];
    const found = candidates.find((candidate) => pathExists(candidate)) ?? null;
    return {
        binaryPath: found,
        configuredPath: null,
        source: /** @type {'discovered'} */ ('discovered'),
        searchedPaths: candidates,
    };
}
