// The exact desktop files and update feeds of a release, for both desktop apps.
// Dependency-free: the finalize job runs without a package install.

// Windows 10 version 1803, the first the app runs on. The Electron updater
// compares it with os.release(), so an older Windows is never offered an app
// it cannot start. desktop/scripts/windows/stable.nsh checks it again.
export const windowsFloor = '10.0.17134';

// The last EVB Viewer Next moves its user to EVB Viewer only when the release
// has this file. An Electron release must never get it (desktop/updater/src/selector.rs).
export const nativeMarkerFile = 'evb-viewer-native.json';

/** @param {string} version @param {string} commit */
export const nativeMarker = (version, commit) => JSON.stringify({ schema: 1, version, commit }) + '\n';

/** @typedef {'electron' | 'native'} TDesktopApp */
/** @typedef {{url: string, sha512: string, size: number}} IFeedEntry */

/** @param {string} version */
const windowsProvenance = (version) => ['x64', 'arm64'].map((arch) => `EVB-Viewer-${version}-win-${arch}-provenance.json`);

/**
 * Only a Stable release can carry the native app, and then it has the marker.
 * @param {string} version @param {readonly string[]} files @returns {TDesktopApp}
 */
export function builtDesktopApp(version, files) {
    return files.includes(nativeMarkerFile) && !version.includes('-nightly.') ? 'native' : 'electron';
}

/** @param {string} version @param {TDesktopApp} app @param {boolean} [signedMac] */
export function requiredDesktopFiles(version, app, signedMac = true) {
    const prefix = `EVB-Viewer-${version}-`;
    return [
        `${prefix}arm64.dmg`,
        `${prefix}arm64.zip`,
        `${prefix}x64-setup.exe`,
        `${prefix}arm64-setup.exe`,
        `${prefix}amd64.deb`,
        `${prefix}arm64.deb`,
        ...(signedMac ? ['latest-mac.yml'] : []),
        'latest-win-x64.yml',
        'latest-win-arm64.yml',
        ...(app === 'electron' ? windowsProvenance(version) : [nativeMarkerFile]),
    ];
}

/** Electron-builder's block maps, which an update can do without. @param {string} version @param {TDesktopApp} app */
export function optionalDesktopFiles(version, app) {
    return app === 'electron'
        ? ['arm64.dmg', 'arm64.zip', 'x64-setup.exe', 'arm64-setup.exe'].map((name) => `EVB-Viewer-${version}-${name}.blockmap`)
        : [];
}

const SCALAR = /^(?:'([^'\\]*)'|"([^"\\]*)"|([A-Za-z0-9+/=._:-]+))$/u;

/**
 * Reads only the block layout that both packagers write, so that an inline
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
 * @param {string} name @param {string} text @param {string} version @param {TDesktopApp} app
 * @returns {IFeedEntry[]}
 */
export function readDesktopFeed(name, text, version, app) {
    const { top, entries } = readFeed(name, text);
    const windows = /^latest-win-(x64|arm64)\.yml$/u.exec(name)?.[1];
    if (!windows && name !== 'latest-mac.yml') {
        throw new Error(`${name} is not an update feed of this app`);
    }
    const floor = windows && app === 'native';
    assertKeys(name, top, ['version', 'files', 'path', 'sha512', ...(floor ? ['minimumSystemVersion'] : [])], ['size', 'releaseDate']);
    if (floor && top.get('minimumSystemVersion') !== windowsFloor) {
        throw new Error(`${name} must have minimumSystemVersion ${windowsFloor}, not ${top.get('minimumSystemVersion')}`);
    }
    if (top.get('version') !== version) {
        throw new Error(`${name} is for version ${top.get('version')}, not ${version}`);
    }
    const prefix = `EVB-Viewer-${version}-`;
    const wanted = windows
        ? [`${prefix}${windows}-setup.exe`]
        : [`${prefix}arm64.zip`, ...(app === 'electron' ? [`${prefix}arm64.dmg`] : [])];
    if (top.get('path') !== wanted[0] || entries.map((entry) => entry.get('url')).join('\n') !== wanted.join('\n')) {
        throw new Error(`${name} must list only ${wanted.join(' and ')} in files[], and ${wanted[0]} in path`);
    }
    const files = entries.map((entry) => {
        assertKeys(name, entry, ['url', 'sha512', 'size'], ['blockMapSize', 'isAdminRightsRequired']);
        const size = Number(entry.get('size'));
        if (!Number.isSafeInteger(size) || size <= 0) {
            throw new Error(`${name} has no valid size for ${entry.get('url')}`);
        }
        return { url: entry.get('url') ?? '', sha512: entry.get('sha512') ?? '', size };
    });
    const [first] = files;
    if (top.get('sha512') !== first?.sha512 || (top.has('size') && Number(top.get('size')) !== first?.size)) {
        throw new Error(`${name} gives two different values for sha512 or size of ${first?.url}`);
    }
    return files;
}
