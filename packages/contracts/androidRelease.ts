// Pin the public certificate here after the release keystore has been provisioned.
// A null pin must disable distribution, never relax certificate verification.
export const ANDROID_SIGNING_CERT_SHA256: string | null = '9ef0a9476925bacd3b06d473fc0be0fb6530d2225a5527b2adf602967012420f';

function releaseParts(version: string) {
    const match = /^v?(0|[1-9]\d?)\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,3})$/u.exec(version);
    if (!match || Number(match[1]) > 20) {
        throw new RangeError('Invalid Android release version');
    }
    return { major: Number(match[1]), minor: Number(match[2]), patch: Number(match[3]) };
}

export function androidVersionCode(version: string, drill = false) {
    const { major, minor, patch } = releaseParts(version);
    const code = major * 100_000_000 + minor * 100_000 + patch * 10;
    if (!drill && code === 0) {
        throw new RangeError('Android versionCode must be positive');
    }
    return drill ? 1 : code;
}

export function androidReleaseNames(version: string) {
    const { major, minor, patch } = releaseParts(version);
    const prefix = `EVB-Viewer-${major}.${minor}.${patch}-android`;
    return {
        apk: `${prefix}-arm64.apk`,
        manifest: `${prefix}-web-manifest.json`,
        signature: `${prefix}-web-manifest.json.sig`,
        zip: `${prefix}-web.zip`,
        provenance: `${prefix}-arm64-provenance.json`,
    };
}
