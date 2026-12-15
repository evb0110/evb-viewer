import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { ANDROID_SIGNING_CERT_SHA256, androidVersionCode } from '@contracts/androidRelease';
import { parseAndroidOtaTrust } from '../release/androidOtaTrust.mjs';
import { isReleaseTagForChannel, parseReleaseChannel } from '../../packages/contracts/releaseChannels.mjs';

// Validate public configuration before the packaging script materializes either signing key.
export function androidReleaseConfig(env: NodeJS.ProcessEnv) {
    const channel = parseReleaseChannel(env.EVB_RELEASE_CHANNEL);
    const drill = env.DRILL === 'true';
    const tag = env.TAG;
    if (!['true', 'false'].includes(env.DRILL ?? '') || !tag || !isReleaseTagForChannel(tag, channel, drill)) {
        throw new Error('Invalid Android release tag for the requested channel and drill mode');
    }
    const packageId = 'com.evbviewer.app';
    const code = androidVersionCode(drill ? '0.0.0' : tag, drill, channel);
    if (drill) {
        return { packageId, code, certificate: null };
    }
    // Both public channels update the same installed app and must match its
    // reviewed APK certificate and the same production OTA trust bundle.
    const certificate = ANDROID_SIGNING_CERT_SHA256;
    if (!certificate || !/^[a-f0-9]{64}$/u.test(certificate) || certificate !== env.EXPECTED_ANDROID_CERT) {
        throw new Error('Expected the audited EVB Viewer Android signing certificate pin');
    }
    const floor = Number(env.EVB_ANDROID_MIN_SHELL_VERSION_CODE);
    if (!/^[1-9]\d*$/u.test(env.EVB_ANDROID_MIN_SHELL_VERSION_CODE ?? '') || !Number.isSafeInteger(floor) || floor > code) {
        throw new Error('Invalid Android minimum shell version code');
    }
    const trust = parseAndroidOtaTrust(env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '');
    if (!trust.has(env.EVB_ANDROID_OTA_KEY_ID ?? '')) {
        throw new Error('Android OTA signing key ID is not part of the release trust bundle');
    }
    return { packageId, code, certificate };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const { packageId, code, certificate } = androidReleaseConfig(process.env);
    console.log(packageId, code, certificate ?? 'drill');
}
