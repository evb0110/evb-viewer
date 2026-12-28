// Keep the grammar dependency-free: release gates also use it before pnpm install.
export const MAC_ONLY_MARKER = 'evb-viewer-mac-only.json';
export const RELEASE_CHANNELS = Object.freeze(['stable', 'nightly']);
const baseVersion = String.raw`(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)`;
export const RELEASE_TAG_PATTERN = new RegExp(`^v${baseVersion}$`, 'u');
export const NIGHTLY_TAG_PATTERN = new RegExp(String.raw`^v${baseVersion}-nightly\.(\d{8})\.([1-9]\d?)$`, 'u');
export const DRILL_TAG_PATTERN = /^v0\.0\.0-drill\.\d+$/u;
export const NIGHTLY_DRILL_TAG_PATTERN = /^v0\.0\.0-nightly\.drill\.\d+$/u;

/** @param {unknown} channel */
export function parseReleaseChannel(channel) {
    if (channel === 'stable' || channel === 'nightly') {
        return channel;
    }
    throw new RangeError('Expected release channel stable or nightly');
}

/** @param {unknown} tag */
export function parseNightlyTag(tag) {
    if (typeof tag !== 'string') {
        return null;
    }
    const match = NIGHTLY_TAG_PATTERN.exec(tag);
    const date = match?.[1];
    if (!date || date < '20260101') {
        return null;
    }
    // Date.UTC normalizes out-of-range components; compare all of them back.
    const year = Number(date.slice(0, 4));
    const month = Number(date.slice(4, 6)) - 1;
    const day = Number(date.slice(6, 8));
    const parsed = new Date(Date.UTC(year, month, day));
    if (year !== parsed.getUTCFullYear() || month !== parsed.getUTCMonth() || day !== parsed.getUTCDate()) {
        return null;
    }
    return { baseVersion: tag.slice(1, tag.indexOf('-')), date, sequence: Number(match[2]) };
}

/** @param {unknown} version */
export function isNightlyVersion(version) {
    return typeof version === 'string' && parseNightlyTag('v' + version) !== null;
}

/**
 * EVB Viewer versions reserved for drills against the private update feed.
 * `999.0.1` to `999.0.65535`: higher than any release, so every installed
 * version accepts them, and small enough for a Windows version number. No
 * release may use one.
 * `ReleaseTag::is_rehearsal` in desktop/updater keeps the same range.
 *
 * @param {unknown} version
 */
export function isPrivateDrillVersion(version) {
    const patch = typeof version === 'string' ? /^999\.0\.([1-9]\d{0,4})$/u.exec(version)?.[1] : undefined;
    return patch !== undefined && Number(patch) <= 65_535;
}

/** @param {unknown} tag @param {unknown} channel @param {boolean} [drill] */
export function isReleaseTagForChannel(tag, channel, drill = false) {
    if (typeof tag !== 'string') {
        return false;
    }
    if (channel === 'nightly') {
        return drill ? NIGHTLY_DRILL_TAG_PATTERN.test(tag) : parseNightlyTag(tag) !== null;
    }
    return channel === 'stable' && (drill ? DRILL_TAG_PATTERN : RELEASE_TAG_PATTERN).test(tag);
}

/** @param {string} tag */
function tagParts(tag) {
    const nightly = parseNightlyTag(tag);
    if (!nightly && !RELEASE_TAG_PATTERN.test(tag)) {
        throw new RangeError('Expected a stable or dated nightly release tag');
    }
    const version = nightly?.baseVersion ?? tag.slice(1);
    return { version: version.split('.'), nightly };
}

// Compare decimal identifiers by length before digits: even long identifiers
// must not collapse to the same IEEE-754 value. Neither grammar allows padding.
/** @param {string} left @param {string} right */
function compareDigits(left, right) {
    if (left.length !== right.length) {
        return left.length - right.length;
    }
    return left === right ? 0 : left < right ? -1 : 1;
}

/** Ascending SemVer order for distributable tags only. @param {string} left @param {string} right */
export function compareSemverTags(left, right) {
    const a = tagParts(left);
    const b = tagParts(right);
    for (const [index, identifier] of a.version.entries()) {
        const order = compareDigits(identifier, b.version[index]);
        if (order !== 0) {
            return order;
        }
    }
    if (!a.nightly || !b.nightly) {
        return Number(Boolean(b.nightly)) - Number(Boolean(a.nightly));
    }
    return compareDigits(a.nightly.date, b.nightly.date) || a.nightly.sequence - b.nightly.sequence;
}
