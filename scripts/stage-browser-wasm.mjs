import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { BROWSER_WASM_ENGINES } from './wasm-artifacts.mjs';

export const BROWSER_WASM_CONTENT_DIRECTORY = 'wasm/by-content';
export const BROWSER_WASM_IMMUTABLE_CACHE = 'public, max-age=31536000, immutable';

const mapPath = 'app/platform/browser/browserWasmAssets.generated.json';
const sha256 = (/** @type {Buffer | string} */ bytes) => createHash('sha256').update(bytes).digest('hex');

/**
 * @param {(sourcePath: string) => string} memberHash
 */
export function browserWasmCohorts(memberHash) {
    return BROWSER_WASM_ENGINES.map((engine) => {
        const members = engine.members.toSorted().map((sourcePath) => ({
            name: path.posix.basename(sourcePath),
            sourcePath,
            sha256: memberHash(sourcePath),
        }));
        const cohort = sha256(JSON.stringify(['evb-browser-wasm-v1', members.map(({ name, sha256 }) => [name, sha256])]));
        return {
            ...engine,
            members: members.map((member) => ({
                ...member,
                key: `${BROWSER_WASM_CONTENT_DIRECTORY}/${cohort}/${member.name}`,
            })),
        };
    });
}

/** @param {string} root */
export function readStagedBrowserWasmCohorts(root) {
    return browserWasmCohorts((sourcePath) => sha256(readFileSync(path.join(root, sourcePath))));
}

/** @param {ReturnType<typeof browserWasmCohorts>} cohorts */
function serializeBrowserMap(cohorts) {
    return `${JSON.stringify(
        Object.fromEntries(cohorts.flatMap(({ members }) => members.map(({ name, key, sha256 }) => [name, { path: `/${key}`, sha256 }]))),
        null,
        2,
    )}\n`;
}

/**
 * Writes a well-formed map for a checkout whose WASM is not staged, so modules
 * that import it still load. Its digests name no real bytes: a test that loads
 * WASM fails instead of passing on a stand-in.
 * @param {string} root
 */
export function writeUnstagedBrowserWasmMap(root) {
    if (existsSync(path.join(root, 'public/wasm'))) {
        throw new Error('Browser WASM is staged; refusing to replace its map');
    }
    writeFileSync(path.join(root, mapPath), serializeBrowserMap(browserWasmCohorts((sourcePath) => sha256(`unstaged ${sourcePath}`))));
}

/** @param {string} root */
export function assertBrowserWasmMap(root, cohorts = readStagedBrowserWasmCohorts(root)) {
    if (readFileSync(path.join(root, mapPath), 'utf8') !== serializeBrowserMap(cohorts)) {
        throw new Error('Generated browser WASM map differs from the staged cohorts');
    }
    return cohorts;
}

/**
 * Checks whether the staged `public/wasm/by-content` tree and generated map
 * already match the expected cohorts byte-for-byte so repeated invocations are
 * read-only and never delete files out from under concurrent readers.
 * @param {string} root
 * @param {ReturnType<typeof browserWasmCohorts>} cohorts
 * @param {string} serializedMap
 */
function isStagedBrowserWasmCurrent(root, cohorts, serializedMap) {
    const mapFile = path.join(root, mapPath);
    const directory = path.join(root, 'public', BROWSER_WASM_CONTENT_DIRECTORY);
    try {
        if (readFileSync(mapFile, 'utf8') !== serializedMap) {
            return false;
        }
        const expectedKeys = new Set();
        for (const { members } of cohorts) {
            for (const { key, sha256: expectedSha } of members) {
                const rel = key.slice(BROWSER_WASM_CONTENT_DIRECTORY.length + 1);
                expectedKeys.add(rel);
                const filePath = path.join(directory, rel);
                if (sha256(readFileSync(filePath)) !== expectedSha) {
                    return false;
                }
            }
        }
        /** @type {string[]} */
        const actualFiles = [];
        /** @param {string} currentDir @param {string} prefix */
        const walk = (currentDir, prefix) => {
            for (const entry of readdirSync(currentDir, { withFileTypes: true })) {
                const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
                const fullPath = path.join(currentDir, entry.name);
                if (entry.isDirectory()) {
                    walk(fullPath, rel);
                } else {
                    actualFiles.push(rel);
                }
            }
        };
        walk(directory, '');
        return actualFiles.length === expectedKeys.size && actualFiles.every((file) => expectedKeys.has(file));
    } catch {
        return false;
    }
}

/** @param {string} root */
export function stageBrowserWasmCohorts(root) {
    const stagedBytes = new Map();
    const cohorts = browserWasmCohorts((sourcePath) => {
        const bytes = readFileSync(path.join(root, sourcePath));
        stagedBytes.set(sourcePath, bytes);
        return sha256(bytes);
    });
    const serializedMap = serializeBrowserMap(cohorts);
    if (isStagedBrowserWasmCurrent(root, cohorts, serializedMap)) {
        return;
    }
    const directory = path.join(root, 'public', BROWSER_WASM_CONTENT_DIRECTORY);
    const scratchRoot = path.join(root, '.tmp');
    mkdirSync(scratchRoot, { recursive: true });
    const scratch = mkdtempSync(path.join(scratchRoot, 'browser-wasm-'));
    const staged = path.join(scratch, 'by-content');
    const previous = path.join(scratch, 'previous');
    const map = path.join(scratch, 'map.json');
    try {
        for (const { members } of cohorts) {
            for (const { sourcePath, key } of members) {
                const destination = path.join(staged, key.slice(BROWSER_WASM_CONTENT_DIRECTORY.length + 1));
                mkdirSync(path.dirname(destination), { recursive: true });
                writeFileSync(destination, stagedBytes.get(sourcePath));
            }
        }
        writeFileSync(map, serializedMap);
        mkdirSync(path.dirname(directory), { recursive: true });
        let movedPrevious = false;
        if (existsSync(directory)) {
            try {
                renameSync(directory, previous);
                movedPrevious = true;
            } catch (error) {
                if (/** @type {NodeJS.ErrnoException} */ (error).code !== 'ENOENT') {
                    throw error;
                }
            }
        }
        try {
            renameSync(staged, directory);
        } catch (error) {
            if (movedPrevious && !existsSync(directory)) {
                try {
                    renameSync(previous, directory);
                } catch {
                    // Leave best-effort restore failure to original error.
                }
            }
            throw error;
        }
        const mapDestination = path.join(root, mapPath);
        mkdirSync(path.dirname(mapDestination), { recursive: true });
        renameSync(map, mapDestination);
    } finally {
        rmSync(scratch, { recursive: true, force: true });
    }
}
