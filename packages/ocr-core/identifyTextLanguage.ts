import { AVAILABLE_OCR_LANGUAGES, type TOcrLanguageScript, type TOcrLanguageCode } from '@contracts/ocrLanguages';
import { hasLongSSignature } from '@ocr-core/earlyPrintReading';
import { foldOcrLanguageText, ocrLanguageWords } from '@ocr-core/ocrLanguageFeatures';
import { OCR_LANGUAGE_PROFILES } from '@ocr-core/ocrLanguageProfiles.generated';

interface ILanguageProfile {
    readonly code: TOcrLanguageCode;
    readonly grams: ReadonlyMap<string, number>;
    readonly words: ReadonlyMap<string, number>;
    readonly marks: ReadonlyMap<string, number>;
    readonly letters: number;
}

export interface ITextLanguageMatch {
    readonly code: TOcrLanguageCode;
    readonly confidence: number;
    readonly margin: number;
    readonly likelihood: number;
    readonly earlyPrint: boolean;
    readonly plausible: boolean;
}

function unpack(data: string) {
    const counts = new Map<string, number>();
    for (const token of data.split(' ')) {
        if (token) {
            counts.set(token.slice(0, -1), Math.round(Math.exp((token.charCodeAt(token.length - 1) - 65) / 4)));
        }
    }
    return counts;
}

const profiles = new Map<TOcrLanguageScript, ILanguageProfile[]>();

function profileGroup(script: TOcrLanguageScript) {
    let group = profiles.get(script);
    if (!group) {
        group = AVAILABLE_OCR_LANGUAGES.filter((language) => language.script === script).map(({ code }) => {
            const [grams, words, marks] = OCR_LANGUAGE_PROFILES[code];
            const counts = unpack(grams);
            let letters = 0;
            for (const [gram, count] of counts) {
                if (gram.length === 1) {
                    letters += count;
                }
            }
            return { code, grams: counts, words: unpack(words), marks: unpack(marks), letters };
        });
        profiles.set(script, group);
    }
    return group;
}

/** Interpolate contiguous 1-, 2- and 3-grams, backing off unseen contexts. */
function measure(profile: ILanguageProfile, words: readonly string[], marks: readonly string[]) {
    const { grams } = profile;
    let letters = 0;
    let score = 0;
    for (const word of words) {
        const bounded = '_' + word + '_';
        for (let i = 1; i < bounded.length; i++) {
            const single = bounded[i]!;
            const left = bounded[i - 1]!;
            const uni = ((grams.get(single) ?? 0) + 0.5) / (profile.letters + 20);
            const bi = ((grams.get(left + single) ?? 0) + 6 * uni) / ((grams.get(left) ?? 0) + 6);
            let chance = 0.22 * uni + 0.78 * bi;
            if (i >= 2) {
                const context = bounded.slice(i - 2, i);
                const tri = ((grams.get(context + single) ?? 0) + 5 * bi) / ((grams.get(context) ?? 0) + 5);
                chance = 0.13 * uni + 0.28 * bi + 0.59 * tri;
            }
            score += Math.log(Math.min(1, chance));
            letters++;
        }
        const frequency = profile.words.get(word);
        if (frequency) {
            score += Math.min(3, 0.8 + Math.log1p(frequency));
        }
    }
    for (const char of marks) {
        score += Math.min(3, Math.log1p(profile.marks.get(char) ?? 0));
    }
    return score / Math.max(1, letters);
}

export function identifyTextLanguage(text: string, script: TOcrLanguageScript, preserveMarks = true): ITextLanguageMatch {
    const raw = ocrLanguageWords(text);
    const words = raw.map(foldOcrLanguageText);
    const earlyPrint = script === 'latin' && (text.includes('ſ') || hasLongSSignature(words));
    const restored = earlyPrint ? words.map((word) => word.replace(/f(?=\p{L})/gu, 's')) : null;
    const marks = preserveMarks ? raw.flatMap((word) => [...word].filter((char) => foldOcrLanguageText(char) !== char)) : [];
    const scores = profileGroup(script)
        .map((profile) => {
            const native = measure(profile, words, marks);
            const score = restored ? Math.max(native, measure(profile, restored, marks)) : native;
            return { code: profile.code, score };
        })
        .sort((a, b) => b.score - a.score);
    const best = scores[0]!;
    const margin = best.score - (scores[1]?.score ?? best.score - 1);
    const letters = words.reduce((sum, word) => sum + word.length, 0);
    const scale = Math.min(80, letters * 0.36);
    const confidence = 1 / scores.reduce((sum, item) => sum + Math.exp((item.score - best.score) * scale), 0);
    const plausible = best.score >= -3.42 && new Set(words.join('')).size >= 5;
    if (script === 'greek' && preserveMarks && marks.length > 0) {
        const polytonic = raw.filter((word) => /[\u1F00-\u1FFF]/u.test(word)).length;
        return {
            code: polytonic >= raw.length * 0.2 ? 'grc' : 'ell',
            confidence: 1,
            margin,
            likelihood: best.score,
            earlyPrint,
            plausible,
        };
    }
    return { code: best.code, confidence, margin, likelihood: best.score, earlyPrint, plausible };
}
