import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { getCliErrorMessage } from './lib/cli-error.mjs';
import { assertWasmBinaryAbi } from './lib/wasm-binary-abi.mjs';
import { PREBUILT_WASM_FILES, REQUIRED_WEB_WASM_ASSETS } from './wasm-artifacts.mjs';

const defaultProjectRoot = fileURLToPath(new URL('../', import.meta.url));

/** @param {string} root @param {string} relativePath */
function readStagedFile(root, relativePath) {
    try {
        return readFileSync(path.join(root, relativePath));
    } catch (error) {
        throw new Error(`Cannot read staged WASM asset ${relativePath}: ${getCliErrorMessage(error)}`, { cause: error });
    }
}

/** @param {string} relativePath @param {Uint8Array} bytes @param {import('./wasm-artifacts.mjs').IPrebuiltWasmFile} pin */
function assertPinnedFile(relativePath, bytes, pin) {
    if (bytes.byteLength !== pin.bytes || createHash('sha256').update(bytes).digest('hex') !== pin.sha256) {
        throw new Error(`${relativePath} does not match its pinned size and SHA-256 from ${pin.url}`);
    }
}

/** Every staged module has a reviewed ABI. Upstream renderer modules also have a release pin.
 * @param {string} relativePath @param {Uint8Array<ArrayBuffer>} wasmBytes
 */
export function assertBrowserWasmImportContract(relativePath, wasmBytes) {
    const name = path.basename(relativePath);
    const asset = REQUIRED_WEB_WASM_ASSETS.find((entry) => path.basename(entry.relativePath) === name);
    if (!asset?.abi) {
        throw new Error(`No reviewed WASM import contract for ${name}`);
    }
    const pin = PREBUILT_WASM_FILES.find((entry) => path.basename(entry.publicRelativePath) === name);
    if (pin) {
        assertPinnedFile(relativePath, wasmBytes, pin);
    }
    assertWasmBinaryAbi(wasmBytes, asset.abi, relativePath);
}

/** @param {string} [root] A checkout with staged public/wasm. */
export function checkStagedWasmImportContracts(root = defaultProjectRoot) {
    for (const asset of REQUIRED_WEB_WASM_ASSETS) {
        const relative = `public/${asset.relativePath}`;
        assertBrowserWasmImportContract(relative, readStagedFile(root, relative));
    }
    return REQUIRED_WEB_WASM_ASSETS.length;
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
    try {
        const checked = checkStagedWasmImportContracts();
        console.log(`WASM import contracts passed for ${checked} staged binaries, including their pinned Emscripten pairs.`);
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
