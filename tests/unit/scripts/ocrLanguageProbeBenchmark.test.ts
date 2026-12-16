import { describe, expect, it } from 'vitest';
import { AVAILABLE_OCR_LANGUAGES } from '@contracts/ocrLanguages';
import { scoreLatinProbes } from '@scripts/ocrLanguageProbeBenchmark';

const trials = AVAILABLE_OCR_LANGUAGES.filter(({ script }) => script === 'latin').flatMap(({ code }) =>
    Array.from({ length: 3 }, () => ({ code, predicted: code, confident: true, margin: 1 })),
);

describe('Latin probe controls', () => {
    it('requires readable coverage per language, not a tie on empty recognitions', () => {
        expect(scoreLatinProbes(trials).size).toBe(26);
        expect(() => scoreLatinProbes(trials.slice(1))).toThrow('Missing');
        expect(() => scoreLatinProbes(trials.map((row) => ({ ...row, confident: false })))).toThrow('unreadable');
        expect(() => scoreLatinProbes(trials.map((row) => ({ ...row, predicted: 'eng' })))).toThrow('accuracy');
    });
});
