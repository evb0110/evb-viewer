import { ocrWordTokens } from './ocrWordTokens.mjs';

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
    return ocrWordTokens(normalizeCompatibilityOcrText(value));
}

export function tokenizeFaithfulOcrWords(value) {
    return ocrWordTokens(normalizeFaithfulOcrText(value));
}

/** @returns {number} */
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
    let previous = Array.from({ length: expected.length + 1 }, (_, index) => index);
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

const graphemes = new Intl.Segmenter('und', { granularity: 'grapheme' });

function sharedMarks(left, right) {
    if (!left.length || !right.length) {
        return 0;
    }
    const remaining = [...right];
    let shared = 0;
    for (const mark of left) {
        const index = remaining.indexOf(mark);
        if (index >= 0) {
            remaining.splice(index, 1);
            shared++;
        }
    }
    return shared;
}

/** Report combining marks on matching base graphemes separately from the primary CER. */
export function measureUnicodeMarks(expected, actual) {
    const source = expected.normalize('NFD');
    const reading = actual.normalize('NFD');
    const referenceCount = source.match(MARK_PATTERN)?.length ?? 0;
    const readingCount = reading.match(MARK_PATTERN)?.length ?? 0;
    let retained = 0;
    if (source === reading) {
        retained = referenceCount;
    } else if (referenceCount && readingCount) {
        const split = (text) =>
            Array.from(graphemes.segment(text), ({ segment }) => ({
                base: segment.replace(MARK_PATTERN, ''),
                marks: segment.match(MARK_PATTERN) ?? [],
            }));
        const right = split(reading);
        // Maximize aligned base letters first, then retained marks among equally good alignments.
        const weight = 1 + Math.min(referenceCount, readingCount);
        const row = new Float64Array(right.length + 1);
        for (const letter of split(source)) {
            let diagonal = 0;
            for (let j = 0; j < right.length; j++) {
                const above = row[j + 1];
                const match = letter.base === right[j].base ? diagonal + weight + sharedMarks(letter.marks, right[j].marks) : 0;
                row[j + 1] = Math.max(above, row[j], match);
                diagonal = above;
            }
        }
        retained = row[right.length] % weight;
    }
    return {
        expected: referenceCount,
        actual: readingCount,
        missing: referenceCount - retained,
        extra: readingCount - retained,
        retainedRatio: referenceCount ? retained / referenceCount : Number(readingCount === 0),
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
            return { value: inlineValue.trim(), nextIndex: index };
        }
        const nextValue = argv[index + 1];
        if (nextValue === undefined || nextValue.startsWith('--') || nextValue.trim() === '') {
            throw new Error(`${flag} requires a value`);
        }
        return { value: nextValue.trim(), nextIndex: index + 1 };
    };

    for (let index = 0; index < argv.length; index += 1) {
        const arg = argv[index];
        const equalsIndex = arg.indexOf('=');
        const flag = equalsIndex === -1 ? arg : arg.slice(0, equalsIndex);
        const inlineValue = equalsIndex === -1 ? undefined : arg.slice(equalsIndex + 1);

        if (flag === '--subset') {
            const { value, nextIndex } = requireValue('--subset', inlineValue, index);
            index = nextIndex;
            if (!Object.hasOwn(OCR_QUALITY_SUBSETS, value)) {
                throw new Error(`Unknown OCR quality subset "${value}". Supported subsets: ${Object.keys(OCR_QUALITY_SUBSETS).join(', ')}`);
            }
            subset = value;
            requestedCaseIds.push(...OCR_QUALITY_SUBSETS[value]);
            continue;
        }
        if (flag === '--cases') {
            const { value, nextIndex } = requireValue('--cases', inlineValue, index);
            index = nextIndex;
            requestedCaseIds.push(...splitCaseIds(value, '--cases'));
            continue;
        }
        if (flag === '--case') {
            const { value, nextIndex } = requireValue('--case', inlineValue, index);
            index = nextIndex;
            requestedCaseIds.push(...splitCaseIds(value, '--case'));
            continue;
        }
        if (flag === '--report-json') {
            const { value, nextIndex } = requireValue('--report-json', inlineValue, index);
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
 *   specialCases?: readonly {id: string, kind: 'early-print' | 'syriac-fixture', languages: readonly string[], requiredModels?: readonly string[]}[],
 * }} sources
 */
export function buildOcrQualityCaseCatalog({ legacyCases, languageCodes, mixedDocuments, specialCases = [] }) {
    /** @type {Map<string, {id: string, kind: 'legacy' | 'language' | 'mixed' | 'control' | 'early-print' | 'syriac-fixture', languages: string[], languageParam: string, requiredModels?: string[]}>} */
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

    for (const special of specialCases) {
        const languages = [...special.languages];
        byId.set(special.id, {
            id: special.id,
            kind: special.kind,
            languages,
            languageParam: languages.join('+'),
            ...(special.requiredModels ? { requiredModels: [...special.requiredModels] } : {}),
        });
    }

    return byId;
}

const MODEL_SUBLANGUAGES = Object.freeze({
    ell: Object.freeze(['grc']),
});

/**
 * Resolve requested case IDs against the catalog and compute the minimal
 * deduplicated list of tessdata models needed to run them. Rejects any unknown
 * case ID fail-closed.
 *
 * @param {readonly string[]} requestedCaseIds
 * @param {ReadonlyMap<string, {id: string, kind: 'legacy' | 'language' | 'mixed' | 'control' | 'early-print' | 'syriac-fixture', languages: string[], languageParam: string, requiredModels?: string[]}>} catalog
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
    const addModel = (code) => {
        if (!seenModels.has(code)) {
            seenModels.add(code);
            requiredModels.push(code);
            const sublanguages = MODEL_SUBLANGUAGES[code];
            if (sublanguages) {
                for (const sub of sublanguages) {
                    addModel(sub);
                }
            }
        }
    };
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
        for (const model of entry.requiredModels ?? entry.languages) {
            addModel(model);
        }
    }
    return {
        cases,
        requiredModels,
    };
}

const EARLY_PRINT_REQUIRED_WORDS = Object.freeze([
    'uſque',
    'Paſchæ',
    'Cœna',
    'Chriſti',
    'feſto',
    'Eccleſiæ',
    'hæc',
    'Sanctorum',
    'Defunctorum',
    'depoſitionis',
    'prædicta',
]);
const EARLY_PRINT_FORBIDDEN_MISREADS = /ufque|Pafchz|Ecclefix|Defun&torum|San&torum/gu;
const EARLY_PRINT_MIN_WORD_ACCURACY = 0.92;

/**
 * Share of the ground-truth transcription's words present in `reading`, in order.
 */
export function wordsReadRight(transcription, reading) {
    const tokenize = (text) => text.replace(/-\n/gu, '').match(/[\p{L}&]+/gu) ?? [];
    const expected = tokenize(transcription);
    if (expected.length === 0) {
        return 1;
    }
    const read = tokenize(reading);
    let previous = new Array(read.length + 1).fill(0);
    for (const word of expected) {
        const current = [0];
        read.forEach((candidate, index) => {
            current.push(candidate === word ? previous[index] + 1 : Math.max(previous[index + 1], current[index]));
        });
        previous = current;
    }
    return previous[read.length] / expected.length;
}

/**
 * Evaluate the 1677 breviary early-print reading against its transcription and
 * long-s / ligature / real-f invariants.
 */
export function evaluateEarlyPrintReading(transcription, actual) {
    const normalized = actual.normalize('NFC');
    const wordAccuracy = wordsReadRight(transcription, normalized);
    const missingWords = EARLY_PRINT_REQUIRED_WORDS.filter((word) => !normalized.includes(word));
    const forbiddenMisreads = [...new Set(normalized.match(EARLY_PRINT_FORBIDDEN_MISREADS) ?? [])];
    const officiumFitCount = (normalized.match(/\bOfficium fit\b/gu) ?? []).length;
    const failures = [];
    if (!(wordAccuracy > EARLY_PRINT_MIN_WORD_ACCURACY)) {
        failures.push(`word accuracy ${wordAccuracy.toFixed(4)} is not > ${EARLY_PRINT_MIN_WORD_ACCURACY}`);
    }
    if (missingWords.length > 0) {
        failures.push(`missing early-print words: ${missingWords.join(', ')}`);
    }
    if (forbiddenMisreads.length > 0) {
        failures.push(`contains early-print misreads: ${forbiddenMisreads.join(', ')}`);
    }
    if (officiumFitCount !== 2) {
        failures.push(`expected 2 occurrences of "Officium fit", got ${officiumFitCount}`);
    }
    return {
        wordAccuracy,
        missingWords,
        forbiddenMisreads,
        officiumFitCount,
        passed: failures.length === 0,
        failures,
    };
}

const SYRIAC_EUSEBIUS_ANCHOR_WORDS = Object.freeze(['ܒܛܝܠܘܬܐ', 'ܡܡܙܓܐܝܬ', 'ܦܘܠܚܢܐ', 'ܒܫܘܠܛܢܐ', 'ܫܘܒܩܢܐ', 'ܐܫܬܚܠܦ', 'ܠܡܥܒܕ']);
const SYRIAC_EUSEBIUS_MIN_WORDS = 150;
const SYRIAC_EUSEBIUS_MIN_MEAN_CONFIDENCE = 70;

/**
 * Count words containing at least one Syriac Unicode letter/mark.
 */
export function countSyriacWords(text) {
    return tokenizeFaithfulOcrWords(text).filter((token) => /\p{Script=Syriac}/u.test(token)).length;
}

/**
 * Evaluate the real 1898 Eusebius Syriac page 40 output across raw OCR, viewer text,
 * Poppler text, and checkpoint mean confidence.
 */
export function evaluateSyriacHistoricalReading({ rawText, viewerText, popplerText, meanConfidence }) {
    const rawSyriacWords = countSyriacWords(rawText);
    const viewerSyriacWords = countSyriacWords(viewerText);
    const popplerSyriacWords = countSyriacWords(popplerText);
    const missingAnchors = SYRIAC_EUSEBIUS_ANCHOR_WORDS.filter(
        (word) =>
            !retainsFaithfulCriticalToken(rawText, word) ||
            !retainsFaithfulCriticalToken(viewerText, word) ||
            !retainsFaithfulCriticalToken(popplerText, word),
    );
    const failures = [];
    if (rawSyriacWords < SYRIAC_EUSEBIUS_MIN_WORDS) {
        failures.push(`rawOcr recognized only ${rawSyriacWords} Syriac words (< ${SYRIAC_EUSEBIUS_MIN_WORDS})`);
    }
    if (viewerSyriacWords < SYRIAC_EUSEBIUS_MIN_WORDS) {
        failures.push(`viewerText extracted only ${viewerSyriacWords} Syriac words (< ${SYRIAC_EUSEBIUS_MIN_WORDS})`);
    }
    if (popplerSyriacWords < SYRIAC_EUSEBIUS_MIN_WORDS) {
        failures.push(`popplerText extracted only ${popplerSyriacWords} Syriac words (< ${SYRIAC_EUSEBIUS_MIN_WORDS})`);
    }
    if (meanConfidence === null || !Number.isFinite(meanConfidence) || meanConfidence < SYRIAC_EUSEBIUS_MIN_MEAN_CONFIDENCE) {
        failures.push(`mean confidence ${String(meanConfidence)} is below ${SYRIAC_EUSEBIUS_MIN_MEAN_CONFIDENCE}`);
    }
    if (missingAnchors.length > 0) {
        failures.push(`missing Syriac anchor words: ${missingAnchors.join(', ')}`);
    }
    return {
        rawSyriacWords,
        viewerSyriacWords,
        popplerSyriacWords,
        meanConfidence,
        expectedAnchors: [...SYRIAC_EUSEBIUS_ANCHOR_WORDS],
        missingAnchors,
        passed: failures.length === 0,
        failures,
    };
}

function isValidBox(bbox, maxWidth = null, maxHeight = null) {
    if (!Array.isArray(bbox) || bbox.length !== 4) {
        return false;
    }
    const [left, top, right, bottom] = bbox;
    if (!bbox.every((value) => typeof value === 'number' && Number.isFinite(value))) {
        return false;
    }
    if (!(right > left && bottom > top)) {
        return false;
    }
    if (maxWidth !== null && maxHeight !== null) {
        const eps = 1e-3;
        if (left < -eps || top < -eps || right > maxWidth + eps || bottom > maxHeight + eps) {
            return false;
        }
    }
    return true;
}

function reconstructLayerText(layer) {
    if (!layer || !Array.isArray(layer.blocks)) {
        return '';
    }
    return layer.blocks
        .flatMap((block) =>
            (block.lines ?? []).map((line) =>
                (line.words ?? [])
                    .map((word) => (word.spaceAfter ? `${word.text} ` : word.text))
                    .join('')
                    .trimEnd(),
            ),
        )
        .join('\n');
}

/**
 * Validate text, word boxes, and word confidence invariants on an `evb-engine`
 * per-page checkpoint (`page-{n}.json`).
 */
export function evaluateCheckpointWordQuality({ layer, text, words, meanConfidence, expectNonEmpty = true }) {
    const checkpointWords = Array.isArray(words) ? words : [];
    const layerWords =
        layer && Array.isArray(layer.blocks)
            ? layer.blocks.flatMap((block) => (block.lines ?? []).flatMap((line) => line.words ?? []))
            : [];
    const rasterWidth = typeof layer?.rasterWidthPx === 'number' && layer.rasterWidthPx > 0 ? layer.rasterWidthPx : null;
    const rasterHeight = typeof layer?.rasterHeightPx === 'number' && layer.rasterHeightPx > 0 ? layer.rasterHeightPx : null;

    let invalidLayerBoxCount = 0;
    for (const word of layerWords) {
        if (!isValidBox(word.bbox, rasterWidth, rasterHeight)) {
            invalidLayerBoxCount += 1;
        }
    }

    let invalidWordBoxCount = 0;
    let invalidConfidenceCount = 0;
    let confidenceSum = 0;
    let minConfidence = null;
    let maxConfidence = null;
    for (const word of checkpointWords) {
        if (!isValidBox(word.bbox, rasterWidth, rasterHeight)) {
            invalidWordBoxCount += 1;
        }
        const conf = word.confidence;
        if (typeof conf !== 'number' || !Number.isFinite(conf) || conf < 0 || conf > 100) {
            invalidConfidenceCount += 1;
        } else {
            confidenceSum += conf;
            minConfidence = minConfidence === null ? conf : Math.min(minConfidence, conf);
            maxConfidence = maxConfidence === null ? conf : Math.max(maxConfidence, conf);
        }
    }

    const computedMeanConfidence =
        checkpointWords.length > 0 && invalidConfidenceCount === 0 ? confidenceSum / checkpointWords.length : null;
    const reportedMeanConfidence = typeof meanConfidence === 'number' && Number.isFinite(meanConfidence) ? meanConfidence : null;
    const meanConfidenceMismatch =
        computedMeanConfidence !== null &&
        reportedMeanConfidence !== null &&
        Math.abs(computedMeanConfidence - reportedMeanConfidence) > 1e-2;
    const layerTextMatches = layer === null || layer === undefined ? text === '' : reconstructLayerText(layer) === text;

    const failures = [];
    if (invalidLayerBoxCount > 0) {
        failures.push(`${invalidLayerBoxCount} layer word(s) have invalid or out-of-raster bounding boxes`);
    }
    if (invalidWordBoxCount > 0) {
        failures.push(`${invalidWordBoxCount} checkpoint word(s) have invalid bounding boxes`);
    }
    if (invalidConfidenceCount > 0) {
        failures.push(`${invalidConfidenceCount} checkpoint word(s) have invalid confidence values`);
    }
    if (meanConfidenceMismatch) {
        failures.push(
            `checkpoint meanConfidence ${reportedMeanConfidence.toFixed(3)} differs from word mean ${computedMeanConfidence.toFixed(3)}`,
        );
    }
    if (!layerTextMatches) {
        failures.push('checkpoint text does not match serialized layer text');
    }
    if (expectNonEmpty) {
        if (checkpointWords.length === 0) {
            failures.push('checkpoint recorded 0 words with confidences');
        }
        if (layer !== null && layerWords.length === 0) {
            failures.push('checkpoint layer recorded 0 words');
        }
        if (reportedMeanConfidence === null || !(reportedMeanConfidence > 0)) {
            failures.push(`checkpoint meanConfidence must be positive, got ${String(meanConfidence)}`);
        }
    } else if (checkpointWords.length > 0 || layerWords.length > 0) {
        failures.push(`control page checkpoint expected 0 words, got ${Math.max(checkpointWords.length, layerWords.length)}`);
    }

    return {
        wordCount: checkpointWords.length,
        layerWordCount: layerWords.length,
        meanConfidence: reportedMeanConfidence ?? computedMeanConfidence,
        minConfidence,
        maxConfidence,
        invalidBoxCount: invalidLayerBoxCount + invalidWordBoxCount,
        invalidLayerBoxCount,
        invalidWordBoxCount,
        invalidConfidenceCount,
        layerTextMatches,
        passed: failures.length === 0,
        failures,
    };
}

/**
 * Compare reference and actual recognized word boxes and confidences using the S8
 * IoU matching rule (IoU > 0.25, unmatched penalty 100 confidence points).
 *
 * @param {readonly { text: string, bbox: readonly [number, number, number, number], confidence: number }[]} referenceWords
 * @param {readonly { text: string, bbox: readonly [number, number, number, number], confidence: number }[]} actualWords
 */
export function compareWordBoxesAndConfidence(referenceWords, actualWords) {
    const unused = new Set(actualWords.map((_, index) => index));
    let totalConfidenceDiff = 0;
    let exactBoxCount = 0;
    let matchedCount = 0;
    let matchedIouSum = 0;

    for (const reference of referenceWords) {
        const [rl, rt, rr, rb] = reference.bbox;
        const refArea = Math.max(0, rr - rl) * Math.max(0, rb - rt);
        let bestIou = 0.25;
        let bestIndex = -1;
        for (const index of unused) {
            const [al, at, ar, ab] = actualWords[index].bbox;
            const interW = Math.max(0, Math.min(rr, ar) - Math.max(rl, al));
            const interH = Math.max(0, Math.min(rb, ab) - Math.max(rt, at));
            const interArea = interW * interH;
            const actArea = Math.max(0, ar - al) * Math.max(0, ab - at);
            const unionArea = refArea + actArea - interArea;
            const iou = unionArea > 0 ? interArea / unionArea : 0;
            if (iou > bestIou) {
                bestIou = iou;
                bestIndex = index;
            }
        }
        if (bestIndex >= 0) {
            totalConfidenceDiff += Math.abs(reference.confidence - actualWords[bestIndex].confidence);
            unused.delete(bestIndex);
            matchedCount += 1;
            matchedIouSum += bestIou;
            if (bestIou === 1) {
                exactBoxCount += 1;
            }
        } else {
            totalConfidenceDiff += 100;
        }
    }

    const unmatchedActualCount = unused.size;
    totalConfidenceDiff += 100 * unmatchedActualCount;
    const totalCount = referenceWords.length + unmatchedActualCount;
    const refText = normalizeFaithfulOcrText(referenceWords.map((w) => w.text).join(' '));
    const actText = normalizeFaithfulOcrText(actualWords.map((w) => w.text).join(' '));

    return {
        exactBoxCount,
        matchedCount,
        unmatchedReferenceCount: referenceWords.length - matchedCount,
        unmatchedActualCount,
        totalCount,
        confidenceMae: totalConfidenceDiff / Math.max(1, totalCount),
        meanMatchedIou: matchedCount === 0 ? (referenceWords.length === 0 ? 1 : 0) : matchedIouSum / matchedCount,
        textMatches: refText === actText,
    };
}
