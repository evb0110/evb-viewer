import { execFileSync } from 'node:child_process';
import { readdirSync, statSync } from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { assertPackagedWasmAbi } from '../lib/clientShellBundle.mjs';
import { assertBrowserWasmMap } from '../stage-browser-wasm.mjs';

const projectRoot = path.resolve(import.meta.dirname, '../..');
const apkPrefix = 'assets/public/';

/** @param {string} root */
function listPublicFiles(root) {
    return readdirSync(root, { recursive: true, withFileTypes: true })
        .filter((entry) => entry.isFile())
        .map((entry) => path.relative(root, path.join(entry.parentPath, entry.name)).split(path.sep).join('/'));
}

/**
 * Verify the final APK, not just Gradle's input directory. Never extract an
 * archive onto disk: only read members named by the verified WASM map.
 * @param {string} bundle Android APK or its staged public directory
 */
export function assertAndroidBundle(bundle) {
    const members = assertBrowserWasmMap(projectRoot).flatMap(({ members }) => members);
    const isDirectory = statSync(bundle).isDirectory();
    const files = isDirectory
        ? listPublicFiles(bundle)
        : execFileSync('unzip', ['-Z1', bundle], { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 })
              .split(/\r?\n/u)
              .filter((name) => name.startsWith(apkPrefix) && !name.endsWith('/'))
              .map((name) => name.slice(apkPrefix.length));

    for (const required of ['index.html', 'licenses/THIRD-PARTY-NOTICES.txt']) {
        if (!files.includes(required)) {
            throw new Error(`Android bundle missing ${required}`);
        }
    }
    const expected = new Set(members.map(({ key }) => key));
    for (const file of files) {
        if (file.startsWith('wasm/') && !expected.delete(file)) {
            throw new Error(`Unexpected or duplicate Android WASM file: ${file}`);
        }
    }
    if (expected.size) {
        throw new Error(`Missing Android WASM files: ${[...expected].join(', ')}`);
    }

    if (isDirectory) {
        assertPackagedWasmAbi(bundle, members, 'Android');
    } else {
        assertPackagedWasmAbi('', members, 'Android', (file) =>
            execFileSync('unzip', ['-p', bundle, apkPrefix + file.split(path.sep).join('/')], { maxBuffer: 64 * 1024 * 1024 }),
        );
    }
    return files;
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
    if (!process.argv[2]) {
        throw new Error('Usage: node scripts/android/assertAndroidBundle.mjs <apk-or-public-directory>');
    }
    const files = assertAndroidBundle(path.resolve(process.argv[2]));
    console.log(`Verified Android WASM hashes and ABI (${files.filter((file) => file.startsWith('wasm/')).length} files)`);
}
