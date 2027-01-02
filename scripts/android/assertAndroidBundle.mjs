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
    const members = assertBrowserWasmMap(projectRoot)
        .filter(({ android }) => android)
        .flatMap(({ members }) => members);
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
        if ((file.startsWith('wasm/') || file.endsWith('.wasm')) && !expected.delete(file)) {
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
        throw new Error('Usage: node scripts/android/assertAndroidBundle.mjs <apk-or-public-directory> [processor ...]');
    }
    const files = assertAndroidBundle(path.resolve(process.argv[2]));
    if (!statSync(process.argv[2]).isDirectory()) {
        assertEngine(process.argv[2], process.argv.length > 3 ? process.argv.slice(3) : ['arm64-v8a']);
        console.log('Verified Android engine ABIs and 16 KiB ELF and APK alignment');
    }
    console.log(`Verified Android WASM hashes and ABI (${files.filter((file) => file.startsWith('wasm/')).length} files)`);
}

/** @param {string} apk @param {readonly string[]} abis */
function assertEngine(apk, abis) {
    const paths = execFileSync('unzip', ['-Z1', apk], { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 })
        .split(/\r?\n/u)
        .filter((file) => file.startsWith('lib/') && !file.endsWith('/'));
    if (paths.length !== abis.length) {
        throw new Error('Unexpected Android native libraries: ' + paths.join(', '));
    }
    for (const abi of abis) {
        const file = 'lib/' + abi + '/libevb_engine.so';
        if (!paths.includes(file)) {
            throw new Error('Missing ' + file);
        }
        const elf = execFileSync('unzip', ['-p', apk, file], { maxBuffer: 256 * 1024 * 1024 });
        if (elf.readUInt32BE() !== 0x7f454c46 || elf[4] !== 2 || elf[5] !== 1 || elf.readUInt16LE(18) !== (abi === 'x86_64' ? 62 : 183)) {
            throw new Error('Unexpected ELF architecture in ' + file);
        }
        // ELF64 program header table. Every PT_LOAD must support 16 KiB pages.
        let loads = 0;
        for (let index = 0; index < elf.readUInt16LE(56); index += 1) {
            const offset = Number(elf.readBigUInt64LE(32)) + index * elf.readUInt16LE(54);
            if (elf.readUInt32LE(offset) === 1) {
                loads += 1;
                if (
                    elf.readBigUInt64LE(offset + 48) < 16384n ||
                    (elf.readBigUInt64LE(offset + 8) - elf.readBigUInt64LE(offset + 16)) % 16384n !== 0n
                ) {
                    throw new Error('Unaligned ELF segment in ' + file);
                }
            }
        }
        if (!loads) {
            throw new Error('No loadable segments in ' + file);
        }
    }
    const sdk = process.env.ANDROID_HOME;
    execFileSync(sdk ? path.join(sdk, 'build-tools/36.0.0/zipalign') : 'zipalign', ['-c', '-P', '16', '4', apk]);
}
