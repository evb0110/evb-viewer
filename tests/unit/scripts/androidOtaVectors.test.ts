import { createPublicKey, verify } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import fixture from '../../fixtures/android/ota/vectors.json';

describe('Android raw-byte Ed25519 vectors shared with OtaTest', () => {
    it('verifies each exact payload, including signed negative path cases, but not normalized JSON', () => {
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
});
