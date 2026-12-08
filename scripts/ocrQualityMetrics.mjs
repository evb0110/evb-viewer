const WORD_PATTERN = /[\p{L}\p{N}](?:[\p{L}\p{M}\p{N}]|[-./](?=[\p{L}\p{M}\p{N}]))*/gu;

const FAITHFUL_NORMALIZATION = 'NFC';
const COMPATIBILITY_NORMALIZATION = 'NFKC + lowercase(und) + Unicode dash folding';
const OCR_WHITESPACE_POLICY = 'collapse Unicode whitespace runs to ASCII spaces and trim the ends';
const OCR_WORD_TOKENIZER = 'letters, marks and numbers, with internal hyphen, slash or dot separators';
const MARK_PATTERN = /\p{M}/gu;

function normalizeWhitespace(value) {
    return value.replace(/\s+/gu, ' ').trim();
}

/** Primary score normalization. It preserves case, marks, punctuation and numeral forms. */
export function normalizeFaithfulOcrText(value) {
    return normalizeWhitespace(value.normalize('NFC'));
}

/** Compatibility score normalization retained for existing benchmark consumers. */
export function normalizeCompatibilityOcrText(value) {
    return normalizeWhitespace(
        value
            .normalize('NFKC')
            .toLocaleLowerCase('und')
            .replace(/[\u2010-\u2015\u2212]/gu, '-'),
    );
}

export function tokenizeOcrWords(value) {
    return normalizeCompatibilityOcrText(value).match(WORD_PATTERN) ?? [];
}

export function tokenizeFaithfulOcrWords(value) {
    return normalizeFaithfulOcrText(value).match(WORD_PATTERN) ?? [];
}

export function editDistance(expected, actual) {
    let start = 0;
    while (start < expected.length && start < actual.length && expected[start] === actual[start]) {
        start += 1;
    }
    let expectedEnd = expected.length;
    let actualEnd = actual.length;
    while (expectedEnd > start && actualEnd > start && expected[expectedEnd - 1] === actual[actualEnd - 1]) {
        expectedEnd -= 1;
        actualEnd -= 1;
    }
    if (expectedEnd === start) {
        return actualEnd - start;
    }
    if (actualEnd === start) {
        return expectedEnd - start;
    }
    if (start > 0 || expectedEnd < expected.length || actualEnd < actual.length) {
        return editDistance(expected.slice(start, expectedEnd), actual.slice(start, actualEnd));
    }
    if (expected.length > actual.length) {
        return editDistance(actual, expected);
    }
    let previous = Array.from({length: expected.length + 1}, (_, index) => index);
    for (let actualIndex = 0; actualIndex < actual.length; actualIndex += 1) {
        const current = [actualIndex + 1];
        for (let expectedIndex = 0; expectedIndex < expected.length; expectedIndex += 1) {
            current.push(
                Math.min(
                    current[expectedIndex] + 1,
                    previous[expectedIndex + 1] + 1,
                    previous[expectedIndex] + (expected[expectedIndex] === actual[actualIndex] ? 0 : 1),
                ),
            );
        }
        previous = current;
    }
    return previous[expected.length];
}

export function measureOcrQuality(expected, actual) {
    const faithful = measureScore(expected, actual, normalizeFaithfulOcrText, tokenizeFaithfulOcrWords, FAITHFUL_NORMALIZATION);
    const compatibility = measureScore(expected, actual, normalizeCompatibilityOcrText, tokenizeOcrWords, COMPATIBILITY_NORMALIZATION);
    return {
        faithful,
        compatibility,
    };
}

/** Report combining-mark preservation separately from the primary CER. */
export function measureUnicodeMarks(expected, actual) {
    const expectedMarks = expected.normalize('NFC').match(MARK_PATTERN) ?? [];
    const actualMarks = actual.normalize('NFC').match(MARK_PATTERN) ?? [];
    return {
        expected: expectedMarks.length,
        actual: actualMarks.length,
        missing: Math.max(0, expectedMarks.length - actualMarks.length),
        extra: Math.max(0, actualMarks.length - expectedMarks.length),
        retainedRatio:
            expectedMarks.length === 0
                ? actualMarks.length === 0
                    ? 1
                    : 0
                : Math.min(expectedMarks.length, actualMarks.length) / expectedMarks.length,
    };
}

function measureScore(expected, actual, normalize, tokenize, normalization) {
    const normalizedExpected = normalize(expected);
    const normalizedActual = normalize(actual);
    const expectedCharacters = Array.from(normalizedExpected);
    const actualCharacters = Array.from(normalizedActual);
    const expectedWords = tokenize(normalizedExpected);
    const actualWords = tokenize(normalizedActual);
    return {
        cer: editDistance(expectedCharacters, actualCharacters) / Math.max(1, expectedCharacters.length),
        wer: editDistance(expectedWords, actualWords) / Math.max(1, expectedWords.length),
        normalizedExpected,
        normalizedActual,
        expectedScalarCount: expectedCharacters.length,
        actualScalarCount: actualCharacters.length,
        expectedWordCount: expectedWords.length,
        actualWordCount: actualWords.length,
        denominator: {
            cer: Math.max(1, expectedCharacters.length),
            wer: Math.max(1, expectedWords.length),
        },
        referenceEmpty: expectedCharacters.length === 0,
        insertedTextWithEmptyReference: expectedCharacters.length === 0 && actualCharacters.length > 0,
        normalization,
        tokenizer: OCR_WORD_TOKENIZER,
        whitespace: OCR_WHITESPACE_POLICY,
    };
}

export function retainsFaithfulCriticalToken(actual, token) {
    const expectedTokens = tokenizeFaithfulOcrWords(token);
    if (expectedTokens.length !== 1) {
        return false;
    }
    return tokenizeFaithfulOcrWords(actual).includes(expectedTokens[0]);
}

/** Legacy critical-token check. It intentionally uses compatibility normalization. */
export function retainsCriticalToken(actual, token) {
    const expectedTokens = tokenizeOcrWords(token);
    if (expectedTokens.length !== 1) {
        return false;
    }
    return tokenizeOcrWords(actual).includes(expectedTokens[0]);
}

export const OCR_QUALITY_SUBSETS = Object.freeze({
    nightly: Object.freeze(['faded-english-receipt', 'mixed-language-archive-label', 'heb-p2-v2', 'blank-control']),
});

function splitCaseIds(rawValue, flagName) {
    const ids = rawValue
        .split(',')
        .map((entry) => entry.trim())
        .filter(Boolean);
    if (ids.length === 0) {
        throw new Error(`${flagName} requires at least one case ID`);
    }
    return ids;
}

/**
 * Parse CLI arguments for `scripts/test-ocr-quality-corpus.mjs` before any model
 * probing or fixture generation runs. Rejects unknown flags, unknown subsets,
 * and missing values fail-closed.
 *
 * @param {readonly string[]} argv
 */
export function parseOcrQualityCorpusArgs(argv) {
    let subset = null;
    /** @type {string[]} */
    const requestedCaseIds = [];
    let reportJsonPath = null;

    const requireValue = (flag, inlineValue, index) => {
        if (inlineValue !== undefined) {
            if (inlineValue.trim() === '') {
                throw new Error(`${flag} requires a non-empty value`);
            }
            return {value: inlineValue.trim(), nextIndex: index};
        }
        const nextValue = argv[index + 1];
        if (nextValue === undefined || nextValue.startsWith('--') || nextValue.trim() === '') {
            throw new Error(`${flag} requires a value`);
        }
        return {value: nextValue.trim(), nextIndex: index + 1};
    };

    for (let index = 0; index < argv.length; index += 1) {
        const arg = argv[index];
        const equalsIndex = arg.indexOf('=');
        const flag = equalsIndex === -1 ? arg : arg.slice(0, equalsIndex);
        const inlineValue = equalsIndex === -1 ? undefined : arg.slice(equalsIndex + 1);

        if (flag === '--subset') {
            const {value, nextIndex} = requireValue('--subset', inlineValue, index);
            index = nextIndex;
            if (!Object.hasOwn(OCR_QUALITY_SUBSETS, value)) {
                throw new Error(`Unknown OCR quality subset "${value}". Supported subsets: ${Object.keys(OCR_QUALITY_SUBSETS).join(', ')}`);
            }
            subset = value;
            requestedCaseIds.push(...OCR_QUALITY_SUBSETS[value]);
            continue;
        }
        if (flag === '--cases') {
            const {value, nextIndex} = requireValue('--cases', inlineValue, index);
            index = nextIndex;
            requestedCaseIds.push(...splitCaseIds(value, '--cases'));
            continue;
        }
        if (flag === '--case') {
            const {value, nextIndex} = requireValue('--case', inlineValue, index);
            index = nextIndex;
            requestedCaseIds.push(...splitCaseIds(value, '--case'));
            continue;
        }
        if (flag === '--report-json') {
            const {value, nextIndex} = requireValue('--report-json', inlineValue, index);
            index = nextIndex;
            reportJsonPath = value;
            continue;
        }
        throw new Error(`Unknown OCR quality corpus argument: ${arg}`);
    }

    const dedupedCaseIds = [...new Set(requestedCaseIds)];
    return {
        mode: dedupedCaseIds.length > 0 ? 'selected' : 'full',
        subset,
        requestedCaseIds: dedupedCaseIds,
        reportJsonPath,
    };
}

/**
 * Build the lookup catalog of all selectable OCR quality cases and their
 * required tessdata model codes.
 *
 * @param {{
 *   legacyCases: readonly {id: string, language: string}[],
 *   languageCodes: readonly string[],
 *   mixedDocuments: readonly {id: string, selectedLanguages: readonly string[], control?: string}[],
 * }} sources
 */
export function buildOcrQualityCaseCatalog({legacyCases, languageCodes, mixedDocuments}) {
    /** @type {Map<string, {id: string, kind: 'legacy' | 'language' | 'mixed' | 'control', languages: string[], languageParam: string}>} */
    const byId = new Map();

    for (const testCase of legacyCases) {
        const languages = testCase.language
            .split('+')
            .map((code) => code.trim())
            .filter(Boolean);
        byId.set(testCase.id, {
            id: testCase.id,
            kind: 'legacy',
            languages,
            languageParam: languages.join('+'),
        });
    }

    for (const code of languageCodes) {
        for (const passageIndex of [1, 2]) {
            for (const variantIndex of [1, 2]) {
                const id = `${code}-p${passageIndex}-v${variantIndex}`;
                byId.set(id, {
                    id,
                    kind: 'language',
                    languages: [code],
                    languageParam: code,
                });
            }
        }
    }

    for (const doc of mixedDocuments) {
        const languages = doc.control ? ['eng'] : [...doc.selectedLanguages];
        byId.set(doc.id, {
            id: doc.id,
            kind: doc.control ? 'control' : 'mixed',
            languages,
            languageParam: languages.join('+'),
        });
    }

    return byId;
}

/**
 * Resolve requested case IDs against the catalog and compute the minimal
 * deduplicated list of tessdata models needed to run them. Rejects any unknown
 * case ID fail-closed.
 *
 * @param {readonly string[]} requestedCaseIds
 * @param {ReadonlyMap<string, {id: string, kind: 'legacy' | 'language' | 'mixed' | 'control', languages: string[], languageParam: string}>} catalog
 */
export function resolveOcrQualitySelection(requestedCaseIds, catalog) {
    if (requestedCaseIds.length === 0) {
        throw new Error('At least one OCR quality case ID must be selected');
    }
    const unknown = requestedCaseIds.filter((id) => !catalog.has(id));
    if (unknown.length > 0) {
        throw new Error(`Unknown OCR quality case ID(s): ${unknown.join(', ')}`);
    }
    const cases = [];
    const seen = new Set();
    const requiredModels = [];
    const seenModels = new Set();
    for (const id of requestedCaseIds) {
        if (seen.has(id)) {
            continue;
        }
        seen.add(id);
        const entry = catalog.get(id);
        if (!entry) {
            throw new Error(`Unknown OCR quality case ID(s): ${id}`);
        }
        cases.push(entry);
        for (const model of entry.languages) {
            if (!seenModels.has(model)) {
                seenModels.add(model);
                requiredModels.push(model);
            }
        }
    }
    return {
        cases,
        requiredModels,
    };
}
