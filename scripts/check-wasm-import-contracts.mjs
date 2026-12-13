import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { getCliErrorMessage } from './lib/cli-error.mjs';
import { assertWasmBinaryAbi } from './lib/wasm-binary-abi.mjs';
import { assertWasmImportContract } from './lib/wasmImportContracts.mjs';
import { getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, REQUIRED_WEB_WASM_ASSETS, WASM_ARTIFACTS } from './wasm-artifacts.mjs';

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

const prebuiltByName = new Map(
    PREBUILT_WASM_FILES.flatMap((pin) => getPrebuiltWasmPublicPaths(pin).map((relativePath) => [path.basename(relativePath), pin])),
);
const firstPartyAbiByName = new Map(
    REQUIRED_WEB_WASM_ASSETS.flatMap((asset) => (asset.abi ? [[path.basename(asset.relativePath), asset.abi]] : [])),
);

/** @param {string} root @param {string} relativePath @param {Uint8Array<ArrayBuffer>} wasmBytes */
export function assertBrowserWasmImportContract(root, relativePath, wasmBytes) {
    const name = path.basename(relativePath);
    const wasmPin = prebuiltByName.get(name);
    assertWasmImportContract(wasmPin ? path.basename(wasmPin.publicRelativePath) : name, wasmBytes);
    if (!wasmPin) {
        return;
    }
    assertPinnedFile(relativePath, wasmBytes, wasmPin);

    const firstPartyAbi = firstPartyAbiByName.get(path.basename(wasmPin.publicRelativePath));
    if (firstPartyAbi) {
        assertWasmBinaryAbi(wasmBytes, firstPartyAbi, relativePath);
        return;
    }

    const gluePath = relativePath.replace(/\.wasm$/u, '.mjs');
    const gluePin = prebuiltByName.get(path.basename(gluePath));
    if (gluePin?.url !== wasmPin.url.replace(/\.wasm$/u, '.mjs')) {
        throw new Error(`No matching Emscripten glue pin for ${relativePath}`);
    }
    assertPinnedFile(gluePath, readStagedFile(root, gluePath), gluePin);
}

/** @param {string} [root] A checkout with staged public/wasm and resources/wasm. */
export function checkStagedWasmImportContracts(root = defaultProjectRoot) {
    let checked = 0;
    for (const { publicRelativePath, desktopRelativePath } of WASM_ARTIFACTS) {
        const bytes = readStagedFile(root, publicRelativePath);
        assertBrowserWasmImportContract(root, publicRelativePath, bytes);
        checked++;
        if (desktopRelativePath) {
            const desktopBytes = readStagedFile(root, desktopRelativePath);
            assertWasmImportContract(path.basename(desktopRelativePath), desktopBytes);
            if (!bytes.equals(desktopBytes)) {
                throw new Error(`${desktopRelativePath} differs from ${publicRelativePath}`);
            }
            checked++;
        }
    }

    for (const wasmPath of PREBUILT_WASM_FILES.flatMap(getPrebuiltWasmPublicPaths).filter((file) => file.endsWith('.wasm'))) {
        assertBrowserWasmImportContract(root, wasmPath, readStagedFile(root, wasmPath));
        checked++;
    }
    return checked;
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
