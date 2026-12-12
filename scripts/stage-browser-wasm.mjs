import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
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

/** @param {string} root */
export function assertBrowserWasmMap(root, cohorts = readStagedBrowserWasmCohorts(root)) {
    if (readFileSync(path.join(root, mapPath), 'utf8') !== serializeBrowserMap(cohorts)) {
        throw new Error('Generated browser WASM map differs from the staged cohorts');
    }
    return cohorts;
}

/** @param {string} root */
export function stageBrowserWasmCohorts(root) {
    const stagedBytes = new Map();
    const cohorts = browserWasmCohorts((sourcePath) => {
        const bytes = readFileSync(path.join(root, sourcePath));
        stagedBytes.set(sourcePath, bytes);
        return sha256(bytes);
    });
    const directory = path.join(root, 'public', BROWSER_WASM_CONTENT_DIRECTORY);
    const scratchRoot = path.join(root, '.tmp');
    mkdirSync(scratchRoot, { recursive: true });
    const scratch = mkdtempSync(path.join(scratchRoot, 'browser-wasm-'));
    const staged = path.join(scratch, 'by-content');
    const map = path.join(scratch, 'map.json');
    try {
        for (const { members } of cohorts) {
            for (const { sourcePath, key } of members) {
                const destination = path.join(staged, key.slice(BROWSER_WASM_CONTENT_DIRECTORY.length + 1));
                mkdirSync(path.dirname(destination), { recursive: true });
                writeFileSync(destination, stagedBytes.get(sourcePath));
            }
        }
        writeFileSync(map, serializeBrowserMap(cohorts));
        rmSync(directory, { recursive: true, force: true });
        renameSync(staged, directory);
        mkdirSync(path.dirname(path.join(root, mapPath)), { recursive: true });
        renameSync(map, path.join(root, mapPath));
    } finally {
        rmSync(scratch, { recursive: true, force: true });
    }
}
