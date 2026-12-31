// The exact desktop files and update feeds of a Stable release.
// Dependency-free: the finalize job runs without a package install.

import {
    MAC_ONLY_MARKER,
    NATIVE_MARKER as nativeMarkerFile,
    compareSemverTags,
    isReleaseTagForChannel,
} from '../../packages/contracts/releaseChannels.mjs';

/** @param {string} version @param {string} commit @param {string} common */
export function macOnlyMarker(version, commit, common) {
    const tag = 'v' + version;
    if (
        !isReleaseTagForChannel(tag, 'stable') ||
        !isReleaseTagForChannel(common, 'stable') ||
        compareSemverTags(tag, common) <= 0 ||
        !/^[0-9a-f]{40}$/u.test(commit)
    ) {
        throw new Error('A Mac-only cut needs a newer Stable version, a commit and a common fallback');
    }
    return JSON.stringify({ schema: 1, version, commit, common }) + '\n';
}

// Windows 10 version 1803, the first the app runs on. The Electron updater
// compares it with os.release(), so an older Windows is never offered an app
// it cannot start. desktop/scripts/windows/stable.nsh checks it again.
export const windowsFloor = '10.0.17134';

// The last EVB Viewer Next moves its user to EVB Viewer only when the release
// has this file. An Electron release must never get it (desktop/updater/src/selector.rs).
export { nativeMarkerFile };

// Limits enforced by the shipped 0.2.0 updater (desktop/updater/src/selector.rs:29-32
// at tag v0.2.0). Every check of final signed assets, feeds and GitHub release records
// reads from this table so a release never exceeds what installed clients accept.
export const shippedUpdaterLimits = Object.freeze({
    landingBytes: 64 * 1024,
    releaseRecordBytes: 2 * 1024 * 1024,
    feedBytes: 64 * 1024,
    artifactBytes: 1024 * 1024 * 1024,
});

/**
 * Checks one final desktop release asset size against the shipped 0.2.0 updater cap:
 * feeds and the native marker are capped at 64 KiB, update files at 1 GiB.
 * @param {string} name @param {number} size
 */
export function assertDesktopAssetSize(name, size) {
    const limit =
        name.endsWith('.yml') || name === nativeMarkerFile || name === MAC_ONLY_MARKER
            ? shippedUpdaterLimits.feedBytes
            : shippedUpdaterLimits.artifactBytes;
    if (!Number.isSafeInteger(size) || size <= 0 || size > limit) {
        throw new Error(`${name} is ${size} bytes, outside the 1..${limit} byte limit of shipped 0.2.0 updaters`);
    }
}

/**
 * Checks the UTF-8 byte length of a GitHub release record against the 2 MiB
 * ceiling of the shipped 0.2.0 updater.
 * @param {string} label @param {string | Uint8Array} record
 */
export function assertReleaseRecordSize(label, record) {
    const size = typeof record === 'string' ? Buffer.byteLength(record, 'utf8') : record.byteLength;
    if (size <= 0 || size > shippedUpdaterLimits.releaseRecordBytes) {
        throw new Error(
            `${label} is ${size} bytes, outside the 1..${shippedUpdaterLimits.releaseRecordBytes} byte limit of shipped 0.2.0 updaters`,
        );
    }
}

/** @param {string} version @param {string} commit */
export const nativeMarker = (version, commit) => JSON.stringify({ schema: 1, version, commit }) + '\n';

/** @typedef {{url: string, sha512: string, size: number}} IFeedEntry */

const SCALAR = /^(?:'([^'\\]*)'|"([^"\\]*)"|([A-Za-z0-9+/=._:-]+))$/u;

/**
 * Reads only the block layout that the packager writes, so that an inline
 * list, a repeated key or a rule we do not know cannot hide behind it.
 * @param {string} name @param {string} text
 */
function readFeed(name, text) {
    /** @type {Map<string, string>} */
    const top = new Map();
    /** @type {Map<string, string>[]} */
    const entries = [];
    let inFiles = false;
    for (const line of text.split(/\r?\n/u)) {
        if (!line) {
            continue;
        }
        if (line === 'files:' && !top.has('files')) {
            top.set('files', '');
            inFiles = true;
            continue;
        }
        const [, indent = '', key = '', raw = ''] = /^( {2}- | {4}|)([A-Za-z0-9]+): (.+)$/u.exec(line) ?? [];
        const scalar = SCALAR.exec(raw);
        if (indent === '  - ' && inFiles) {
            entries.push(new Map());
        }
        inFiles &&= indent !== '';
        const target = indent === '' ? top : inFiles ? entries.at(-1) : undefined;
        if (!scalar || !target || target.has(key)) {
            throw new Error(`${name} has a line outside the known layout: ${line}`);
        }
        target.set(key, scalar[1] ?? scalar[2] ?? scalar[3] ?? '');
    }
    return { top, entries };
}

/** @param {string} name @param {Map<string, string>} values @param {string[]} required @param {string[]} [optional] */
function assertKeys(name, values, required, optional = []) {
    const missing = required.filter((key) => !values.get(key) && key !== 'files');
    const unknown = [...values.keys()].filter((key) => !required.includes(key) && !optional.includes(key));
    if (missing.length || unknown.length) {
        throw new Error(`${name} has the wrong fields: missing [${missing.join(', ')}], unexpected [${unknown.join(', ')}]`);
    }
}

/**
 * Checks one `latest*.yml` against the only content it may have. The caller
 * compares the returned hashes and sizes with the files.
 * @param {string} name @param {string} text @param {string} version
 * @returns {IFeedEntry}
 */
export function readDesktopFeed(name, text, version) {
    const windows = /^latest-win-(x64|arm64)\.yml$/u.exec(name)?.[1];
    if (!windows && name !== 'latest-mac.yml') {
        throw new Error(`${name} is not an update feed of this app`);
    }
    assertDesktopAssetSize(name, Buffer.byteLength(text, 'utf8'));
    const { top, entries } = readFeed(name, text);
    // Shipped 0.2.0 rejects top-level `size` and rejects `minimumSystemVersion`
    // in latest-mac.yml (desktop/updater/src/selector.rs at tag v0.2.0).
    assertKeys(name, top, ['version', 'files', 'path', 'sha512', ...(windows ? ['minimumSystemVersion'] : [])], ['releaseDate']);
    if (windows && top.get('minimumSystemVersion') !== windowsFloor) {
        throw new Error(`${name} must have minimumSystemVersion ${windowsFloor}, not ${top.get('minimumSystemVersion')}`);
    }
    if (top.get('version') !== version) {
        throw new Error(`${name} is for version ${top.get('version')}, not ${version}`);
    }
    const prefix = `EVB-Viewer-${version}-`;
    const wanted = prefix + (windows ? windows + '-setup.exe' : 'arm64.zip');
    const [entry] = entries;
    if (top.get('path') !== wanted || entries.length !== 1 || entry?.get('url') !== wanted) {
        throw new Error(`${name} must list only ${wanted} in files[] and path`);
    }
    assertKeys(name, entry, ['url', 'sha512', 'size']);
    const size = Number(entry.get('size'));
    if (!Number.isSafeInteger(size) || size <= 0 || size > shippedUpdaterLimits.artifactBytes) {
        throw new Error(`${name} has a size outside 1..${shippedUpdaterLimits.artifactBytes} bytes for ${wanted}`);
    }
    const sha512 = entry.get('sha512') ?? '';
    if (top.get('sha512') !== sha512) {
        throw new Error(`${name} gives two different values for sha512 of ${wanted}`);
    }
    return { url: wanted, sha512, size };
}
