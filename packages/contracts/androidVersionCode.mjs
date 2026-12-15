import { isNightlyVersion, parseNightlyTag, parseReleaseChannel } from './releaseChannels.mjs';

// Version codes for all Stable builds remain bit-for-bit compatible with the
// shipped Android parser. A new Nightly gets a unique ordinal in the gap just
// below its Stable base, reserved across dates before any public package cut.
export const ANDROID_NIGHTLY_SLOT_COUNT = 9;

/** @param {string} version */
function stableAndroidVersionCode(version) {
    const match = /^v?(0|[1-9]\d?)\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,3})$/u.exec(version);
    if (!match || Number(match[1]) > 20) {
        throw new RangeError('Invalid Android release version');
    }
    return Number(match[1]) * 100_000_000 + Number(match[2]) * 100_000 + Number(match[3]) * 10;
}

/** @param {string} version */
export function androidNightlyVersionCode(version) {
    const nightly = parseNightlyTag(version.startsWith('v') ? version : `v${version}`);
    if (!nightly || nightly.sequence > ANDROID_NIGHTLY_SLOT_COUNT) {
        throw new RangeError('Invalid Android nightly version: expected a reserved slot from 1 through 9');
    }
    const code = stableAndroidVersionCode(nightly.baseVersion) - (ANDROID_NIGHTLY_SLOT_COUNT + 1) + nightly.sequence;
    if (code <= 1) {
        throw new RangeError('Android nightly versionCode must exceed the isolated drill code');
    }
    return code;
}

/** @param {string} version @param {boolean} [drill] @param {'stable'|'nightly'} [channel] */
export function androidVersionCode(version, drill = false, channel = 'stable') {
    if (parseReleaseChannel(channel) === 'nightly') {
        if (drill && version === '0.0.0') {
            return 1;
        }
        const code = androidNightlyVersionCode(version);
        return drill ? 1 : code;
    }
    const code = stableAndroidVersionCode(version);
    if (!drill && code === 0) {
        throw new RangeError('Android versionCode must be positive');
    }
    return drill ? 1 : code;
}

/** @param {string} version */
export function androidReleaseNames(version) {
    const bare = version.replace(/^v/u, '');
    if (isNightlyVersion(bare)) {
        androidNightlyVersionCode(bare);
    } else {
        androidVersionCode(version);
    }
    const prefix = `EVB-Viewer-${bare}-android`;
    return {
        apk: `${prefix}-arm64.apk`,
        manifest: `${prefix}-web-manifest.json`,
        signature: `${prefix}-web-manifest.json.sig`,
        zip: `${prefix}-web.zip`,
        provenance: `${prefix}-arm64-provenance.json`,
    };
}
