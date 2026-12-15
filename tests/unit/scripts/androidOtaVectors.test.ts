import { createPublicKey, verify } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { verifySignedAndroidManifest } from '@scripts/release/androidReleaseArtifacts.mjs';
import stable from '../../fixtures/android/ota/vectors.json';
// Nightly test vectors use the public example identity from RFC 8032 §7.1, test 1.
import nightly from '../../fixtures/android/ota/nightly-vectors.json';

describe('Android raw-byte Ed25519 vectors shared with OtaTest', () => {
    it.each([stable, nightly])('verifies each exact payload, including signed negative path cases, but not normalized JSON', (fixture) => {
        const key = createPublicKey({
            format: 'jwk',
            key: { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(fixture.key, 'base64').toString('base64url') },
        });
        for (const { raw, signature } of Object.values(fixture.vectors)) {
            const bytes = Buffer.from(signature.sig, 'base64');
            expect(verify(null, Buffer.from(raw), key, bytes)).toBe(true);
            expect(verify(null, Buffer.from(raw.trim()), key, bytes)).toBe(false);
        }
    });

    it('preserves the old Stable format and verifies both new channels under the same signer', () => {
        const certificate = 'c'.repeat(64);
        const stableTag = 'v0.1.612';
        const nightlyTag = 'v0.1.612-nightly.20261215.2';
        const stableOptions = { tag: stableTag, trustedKeys: 'test:' + nightly.key, certificate, channel: 'stable' };
        const nightlyOptions = { ...stableOptions, tag: nightlyTag, channel: 'nightly' };
        const verifyVector = (vector: { raw: string; signature: unknown }, options: typeof stableOptions) =>
            verifySignedAndroidManifest(Buffer.from(vector.raw), JSON.stringify(vector.signature), options);
        expect(verifyVector(stable.vectors.valid, { ...stableOptions, trustedKeys: 'test:' + stable.key }).apk.versionCode).toBe(106_120);
        const stablePackage = verifyVector(nightly.stableCompanion, stableOptions);
        const nightlyPackage = verifyVector(nightly.vectors.valid, nightlyOptions);
        expect(stablePackage.apk.versionCode).toBe(106_120);
        expect(nightlyPackage.apk.versionCode).toBe(106_112);
        expect(stablePackage.apk.signingCertSha256).toBe(nightlyPackage.apk.signingCertSha256);
        expect(nightlyPackage.minShellVersionCode).toBe(stablePackage.minShellVersionCode);
        expect(() => verifyVector(nightly.vectors.valid, { ...nightlyOptions, channel: 'stable' })).toThrow('channel');
        expect(() => verifyVector(nightly.stableCompanion, { ...stableOptions, channel: 'nightly' })).toThrow('channel');
        expect(() => verifyVector(nightly.vectors.wrongApkCode, nightlyOptions)).toThrow('APK identity');
        expect(() => verifyVector(nightly.stableCompanion, { ...stableOptions, certificate: 'd'.repeat(64) })).toThrow('APK identity');
    });
});
