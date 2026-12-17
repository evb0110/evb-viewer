import { getCliErrorMessage } from './lib/cli-error.mjs';
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';

const NATIVE_TOOL_CRATES = ['pdf-image-combine', 'pdf-page-ops', 'scan-cleanup'];

const WORKSPACE_FILES = ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml'];

const CODEC_CRATE = 'evb-image-codecs';
const WASM_CODEC_ARCHIVES = [
    {
        directory: 'src/jpeg_wasm',
        archive: 'libevb_jpeg.a',
        script: 'scripts/build-libjpeg-wasm32.sh',
    },
    {
        directory: 'src/jpx_wasm',
        archive: 'libevb_jpx.a',
        script: 'scripts/build-openjpeg-wasm32.sh',
    },
];

/** @param {string} crateName @returns {string[]} */
export function getNativeExternalBuildInputs(crateName) {
    // Cargo metadata --no-deps omits the workspace's transitive path patch.
    // Include its source in both build IDs and native binary cache receipts.
    const inputs = ['pdf-page-ops', 'pdf-image-combine', 'evb-engine'].includes(crateName)
        ? ['native/jpeg-decoder-compat/Cargo.toml', 'native/jpeg-decoder-compat/src/lib.rs']
        : [];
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

/**
 * In the WASM target the codec crate links checked-in C archives. Check the
 * same bytes as its Cargo build script before a cache hit can skip Cargo.
 * @param {string} projectRoot
 * @param {string} crateName
 */
export function assertWasmCodecArchivesCurrent(projectRoot, crateName) {
    const nativeRoot = path.join(projectRoot, 'native');
    if (!crateClosure(nativeRoot, crateName).includes(CODEC_CRATE)) {
        return;
    }
    const codecRoot = path.join(nativeRoot, CODEC_CRATE);
    for (const { directory, archive, script } of WASM_CODEC_ARCHIVES) {
        const receiptPath = `${directory}/SOURCE.json`;
        const archivePath = `${directory}/${archive}`;
        const recipePath = `../../${script}`;
        try {
            const { inputs, archive: archives } = JSON.parse(readFileSync(path.join(codecRoot, receiptPath), 'utf8'));
            if (!inputs?.[recipePath] || !archives?.[archivePath]) {
                throw new Error(`${receiptPath} must record ${script} and ${archivePath}`);
            }
            for (const [file, expected] of [...Object.entries(inputs), ...Object.entries(archives)]) {
                const actual = createHash('sha256')
                    .update(readFileSync(path.join(codecRoot, file)))
                    .digest('hex');
                if (actual !== expected) {
                    throw new Error(`${file} differs from its archive's receipt`);
                }
            }
        } catch (error) {
            throw new Error(`Stale WASM codec archive ${archivePath}: ${getCliErrorMessage(error)}. Run ${script}.`, { cause: error });
        }
    }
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
 * The codec archives and receipts are in the codec crate's `src/` tree.
 *
 * @param {string} projectRoot
 * @param {string} crateName
 * @param {{wasm?: boolean}} [options]
 * @returns {string}
 */
function hashNativeBuildInputs(projectRoot, crateName, { wasm = false } = {}) {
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
    if (wasm && closure.includes(CODEC_CRATE)) {
        files.push(...WASM_CODEC_ARCHIVES.map(({ script }) => path.join(projectRoot, script)));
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
 * WASM source fingerprint, including external recipes for linked codec archives.
 * @param {string} projectRoot
 * @param {string} crateName
 */
export function computeNativeWasmBuildId(projectRoot, crateName) {
    return hashNativeBuildInputs(projectRoot, crateName, { wasm: true });
}

/** Build IDs keyed by binary name, as the app embeds them. @param {string} projectRoot @returns {Record<string, string>} */
export function computeNativeBuildIds(projectRoot) {
    return Object.fromEntries(NATIVE_TOOL_CRATES.map((crateName) => [`evb-${crateName}`, computeNativeBuildId(projectRoot, crateName)]));
}
