import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';

const NATIVE_TOOL_CRATES = ['pdf-image-combine', 'pdf-page-ops', 'scan-cleanup'];

const WORKSPACE_FILES = ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml'];

// Cargo metadata --no-deps omits transitive [patch.crates-io] sources.
function patchedCodecInputs() {
    return ['jpeg-decoder-compat', 'hayro-jpeg2000'].flatMap((name) => {
        const directory = path.resolve(import.meta.dirname, '..', 'native', name);
        return [
            `native/${name}/Cargo.toml`,
            ...listFiles(path.join(directory, 'src')).map((file) =>
                path
                    .relative(path.resolve(import.meta.dirname, '..'), file)
                    .split(path.sep)
                    .join('/'),
            ),
        ];
    });
}

/** @param {string} crateName @returns {string[]} */
export function getNativeExternalBuildInputs(crateName) {
    const inputs = ['pdf-page-ops', 'pdf-image-combine', 'evb-engine', 'evb-djvu'].includes(crateName) ? patchedCodecInputs() : [];
    if (crateName === 'pdf-page-ops' || crateName === 'evb-engine') {
        inputs.push(
            // Text-box fonts in layout order: the script faces, then the
            // general face. The generated face table the layout reads follows.
            'public/fonts/annotation/NotoSansHebrew-Regular.ttf',
            'public/fonts/annotation/NotoSansSyriac-Regular.ttf',
            'public/fonts/annotation/DejaVuSans.ttf',
            'packages/contracts/annotationFontCoverage.json',
        );
    }
    return inputs;
}

/** @param {string} nativeRoot @param {string} crateName @returns {string[]} */
function crateClosure(nativeRoot, crateName) {
    const closure = new Set();
    const pending = [crateName];
    while (pending.length > 0) {
        const name = /** @type {string} */ (pending.pop());
        if (closure.has(name)) {
            continue;
        }
        closure.add(name);
        const manifest = readFileSync(path.join(nativeRoot, name, 'Cargo.toml'), 'utf8');
        for (const match of manifest.matchAll(/\bpath\s*=\s*"\.\.\/([^"/]+)"/gu)) {
            pending.push(/** @type {string} */ (match[1]));
        }
    }
    return [...closure].sort();
}

/** @param {string} directory @returns {string[]} */
function listFiles(directory) {
    return readdirSync(directory, {
        recursive: true,
        withFileTypes: true,
    })
        .filter((entry) => entry.isFile())
        .map((entry) => path.join(entry.parentPath, entry.name));
}

/**
 * Hash of the sources one native tool is compiled from: the workspace manifests
 * and the manifest, build script and `src/` of every workspace crate it links.
 *
 * @param {string} projectRoot
 * @param {string} crateName
 * @returns {string}
 */
function hashNativeBuildInputs(projectRoot, crateName) {
    const nativeRoot = path.join(projectRoot, 'native');
    const closure = crateClosure(nativeRoot, crateName);
    const files = WORKSPACE_FILES.map((name) => path.join(nativeRoot, name));
    for (const name of closure) {
        files.push(path.join(nativeRoot, name, 'Cargo.toml'), ...listFiles(path.join(nativeRoot, name, 'src')));
        const buildScript = path.join(nativeRoot, name, 'build.rs');
        if (existsSync(buildScript)) {
            files.push(buildScript);
        }
    }
    if (closure.includes('evb-djvu')) {
        files.push(...listFiles(path.join(nativeRoot, 'evb-djvu', 'vendor', 'djvu-iw44')));
    }
    for (const input of getNativeExternalBuildInputs(crateName)) {
        files.push(path.join(projectRoot, input));
    }
    const hash = createHash('sha256');
    for (const file of files.map((filePath) => path.relative(nativeRoot, filePath).split(path.sep).join('/')).sort()) {
        hash.update(`${file}\0`);
        hash.update(readFileSync(path.join(nativeRoot, file)));
        hash.update('\0');
    }
    return hash.digest('hex');
}

/**
 * The desktop build embeds this ID into both the host app and the native tool.
 * @param {string} projectRoot
 * @param {string} crateName
 */
export function computeNativeBuildId(projectRoot, crateName) {
    return hashNativeBuildInputs(projectRoot, crateName).slice(0, 16);
}

/**
 * WASM source fingerprint.
 * @param {string} projectRoot
 * @param {string} crateName
 */
export function computeNativeWasmBuildId(projectRoot, crateName) {
    return hashNativeBuildInputs(projectRoot, crateName);
}

/** Build IDs keyed by binary name, as the app embeds them. @param {string} projectRoot @returns {Record<string, string>} */
export function computeNativeBuildIds(projectRoot) {
    return Object.fromEntries(NATIVE_TOOL_CRATES.map((crateName) => [`evb-${crateName}`, computeNativeBuildId(projectRoot, crateName)]));
}
