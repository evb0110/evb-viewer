import {describe, expect, it} from 'vitest';
import {contentWitness, contentWitnessSync} from '@document-store/contentWitness';

describe('contentWitness short-read guard', () => {
    it('throws the exact short-read error when the reader ends early', async () => {
        await expect(contentWitness(100, async () => new Uint8Array(42))).rejects.toThrow('Content ended at 42 of 100 bytes');
        expect(() => contentWitnessSync(100, () => new Uint8Array(42))).toThrow('Content ended at 42 of 100 bytes');
    });
});
