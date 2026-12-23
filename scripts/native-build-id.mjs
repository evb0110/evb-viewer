import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';

const WORKSPACE_FILES = ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml'];

// Cargo path dependencies do not describe transitive crates.io patches or embedded assets.
/** @param {string} directory */
function nativeInputs(directory) {
    const root = path.resolve(import.meta.dirname, '..');
    return listFiles(path.resolve(root, 'native', directory)).map((file) => path.relative(root, file).split(path.sep).join('/'));
}

function patchedCodecInputs() {
    return ['jpeg-decoder-compat', 'hayro-jpeg2000']
        .flatMap((name) => [`native/${name}/Cargo.toml`, ...nativeInputs(`${name}/src`)])
        .concat(nativeInputs('hayro-jpeg2000/assets').filter((file) => file.endsWith('.icc')));
}

/** @param {string} crateName @returns {string[]} */
export function getNativeExternalBuildInputs(crateName) {
    const inputs = ['pdf-page-ops', 'pdf-image-combine', 'evb-engine', 'evb-djvu'].includes(crateName) ? patchedCodecInputs() : [];
    if (crateName === 'evb-engine' || crateName === 'evb-djvu') {
        for (const name of ['djvu-iw44', 'djvu-jb2']) {
            inputs.push(`native/evb-djvu/vendor/${name}/Cargo.toml`, ...nativeInputs(`evb-djvu/vendor/${name}/src`));
        }
    }
    if (crateName === 'evb-engine' || crateName === 'scan-cleanup') {
        inputs.push(...nativeInputs('evb-ml/models'));
    }
    if (crateName === 'pdf-page-ops' || crateName === 'evb-engine') {
        inputs.push(
            // Text-box fonts in layout order: the script faces, then the
            // general face. The generated face table the layout reads follows.
            'public/fonts/annotation/NotoSansHebrew-Regular.ttf',
            'public/fonts/annotation/NotoSansSyriac-Regular.ttf',
            'public/fonts/annotation/DejaVuSans.ttf',
            'packages/contracts/annotationFontCoverage.json',
            'packages/contracts/text_markup_stroke.rs',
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
