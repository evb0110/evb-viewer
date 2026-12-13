/** @param {string} version */
function releaseParts(version) {
    const match = /^v?(0|[1-9]\d?)\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,3})$/u.exec(version);
    if (!match || Number(match[1]) > 20) {
        throw new RangeError('Invalid Android release version');
    }
    return { major: Number(match[1]), minor: Number(match[2]), patch: Number(match[3]) };
}

/** @param {string} version */
export function androidVersionCode(version, drill = false) {
    const { major, minor, patch } = releaseParts(version);
    const code = major * 100_000_000 + minor * 100_000 + patch * 10;
    if (!drill && code === 0) {
        throw new RangeError('Android versionCode must be positive');
    }
    return drill ? 1 : code;
}
