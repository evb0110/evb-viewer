export { ANDROID_NIGHTLY_SLOT_COUNT, androidNightlyVersionCode, androidReleaseNames, androidVersionCode } from './androidVersionCode.mjs';

// Stable and Nightly replace the same installed package with the same verified
// signer. A missing pin disables distribution; it never relaxes verification.
export const ANDROID_SIGNING_CERT_SHA256: string | null = '9ef0a9476925bacd3b06d473fc0be0fb6530d2225a5527b2adf602967012420f';
