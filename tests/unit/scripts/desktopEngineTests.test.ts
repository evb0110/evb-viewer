import { describe, expect, it } from 'vitest';
import { NOT_ENGINE_TESTS, ranOneTest, selectEngineTests } from '@scripts/ci/desktop-engine-tests.mjs';

const excluded = Object.keys(NOT_ENGINE_TESTS).map((name) => (name.endsWith('::') ? `${name}child` : name));
const listing = (names: readonly string[]) =>
    `${names.map((name) => `${name}: test\n`).join('')}\n${String(names.length)} tests, 0 benchmarks\n`;

describe('desktop engine test selection', () => {
    it('runs every ignored test that has no named reason to stay out', () => {
        expect(selectEngineTests(listing([...excluded, 'save::tests::a_new_test']))).toEqual(['save::tests::a_new_test']);
    });

    it('refuses an exclusion whose test is gone, and an empty selection', () => {
        expect(() => selectEngineTests(listing([...excluded.slice(1), 'save::tests::a_new_test']))).toThrow('are gone');
        expect(() => selectEngineTests(listing(excluded))).toThrow('no engine test');
    });

    it('counts a run without a test as a failure', () => {
        expect(ranOneTest('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 900 filtered out\n')).toBe(true);
        expect(ranOneTest('test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 901 filtered out\n')).toBe(false);
    });
});
