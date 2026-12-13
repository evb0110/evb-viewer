import { describe, expect, it } from 'vitest';
import { measureOtaDelta } from '@scripts/android/measureOtaDelta.mjs';

describe('D3 Android CAS delta measurements', () => {
    const releases = Array.from({ length: 10 }, (_, index) => ({
        tag: `v0.1.${index}`,
        apk: { versionCode: 100000 + index * 10 },
        files: [
            { sha256: 'unchanged', gzSize: 65 },
            { sha256: String(index), gzSize: 35 },
            { sha256: String(index), gzSize: 35 },
        ],
        zipBytes: 100,
    }));
    it('counts changed digests once and includes the 35% boundary', () => {
        const result = measureOtaDelta(releases);
        expect(result.transitions).toHaveLength(9);
        expect(result.median).toBe(0.35);
        expect(result.meetsTarget).toBe(true);
        expect(measureOtaDelta(releases.map((release) => ({ ...release, zipBytes: 99 }))).meetsTarget).toBe(false);
    });
    it('rejects short and backwards histories', () => {
        expect(() => measureOtaDelta(releases.slice(1))).toThrow();
        expect(() => measureOtaDelta([...releases].reverse())).toThrow();
    });
});
