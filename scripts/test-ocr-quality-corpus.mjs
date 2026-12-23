import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { GlobalFonts } from '@napi-rs/canvas';
import { tsImport } from 'tsx/esm/api';
import { resolveExternalPdfOracle } from './externalPdfOracle.mjs';
import {
    buildOcrJobRequest,
    convertDjvuPageToPdf,
    createEvbEngineServer,
    createLosslessRasterPdf,
    extractPageOcrMeasurement,
    extractViewerPageTexts,
    hashFileWithSize,
    OCR_QUALITY_RECOGNITION_PRESETS,
    POOR_SCAN_OCR_RECOGNITION_OPTIONS,
    probeEvbEngineBinary,
    readOcrCheckpoints,
    resolveEvbEngineBinary,
    resolveOcrJobModelInputs,
    runEvbEngineJob,
} from './ocrQualityEngine.mjs';
import {
    buildOcrQualityCaseCatalog,
    evaluateCheckpointWordQuality,
    evaluateEarlyPrintReading,
    evaluateSyriacHistoricalReading,
    measureOcrQuality,
    measureUnicodeMarks,
    normalizeFaithfulOcrText,
    parseOcrQualityCorpusArgs,
    resolveOcrQualitySelection,
    retainsCriticalToken,
    retainsFaithfulCriticalToken,
} from './ocrQualityMetrics.mjs';
import {
    DEGRADATION_PROFILES,
    generateOcrLanguageQualityFixture,
    generateSelectedOcrLanguageQualityPages,
    LANGUAGE_CODES,
    MIXED_DOCUMENT_DEFINITIONS,
    PAGE_DPI,
    realizeOcrQualityProfile,
    renderCorpusImage,
    transformPageGeometry,
} from './ocrLanguageQualityFixtures.mjs';

const execFileAsync = promisify(execFile);
const scriptDir = dirname(fileURLToPath(import.meta.url));
const repositoryRoot = dirname(scriptDir);
const corpus = JSON.parse(await readFile(join(scriptDir, 'fixtures', 'ocr-quality-corpus.json'), 'utf8'));

const EARLY_PRINT_FIXTURE_IMAGE = join(repositoryRoot, 'tests', 'fixtures', 'electron', 'early-print', 'breviary-1677-rubrics.jpg');
const EARLY_PRINT_FIXTURE_GT = join(repositoryRoot, 'tests', 'fixtures', 'electron', 'early-print', 'breviary-1677-rubrics.gt.txt');
const EARLY_PRINT_FIXTURE_DPI = 72;
const SYRIAC_EUSEBIUS_DJVU = join(repositoryRoot, 'tests', 'fixtures', 'electron', 'djvu-fixtures', 'eusebius-syriac-1898-80-pages.djvu');
const SYRIAC_EUSEBIUS_PAGE_NUMBER = 40;
const SYRIAC_EUSEBIUS_DPI = 300;

const SPECIAL_OCR_QUALITY_CASES = Object.freeze([
    Object.freeze({
        id: 'early-print-breviary-1677',
        kind: /** @type {'early-print'} */ ('early-print'),
        languages: Object.freeze(['lat']),
        requiredModels: Object.freeze(['lat', 'ita_old', 'fra', 'lat_dictionary']),
    }),
    Object.freeze({
        id: 'syriac-eusebius-p40',
        kind: /** @type {'syriac-fixture'} */ ('syriac-fixture'),
        languages: Object.freeze(['syr']),
        requiredModels: Object.freeze(['syr']),
    }),
]);

const corpusCatalog = buildOcrQualityCaseCatalog({
    legacyCases: corpus,
    languageCodes: LANGUAGE_CODES,
    mixedDocuments: MIXED_DOCUMENT_DEFINITIONS,
    specialCases: SPECIAL_OCR_QUALITY_CASES,
});

let cliOptions;
let selectedPlan = null;
let runStartedAt = 0n;

function parseOptionalPositiveIntEnv(name) {
    const raw = process.env[name]?.trim();
    if (!raw) {
        return undefined;
    }
    const parsed = Number(raw);
    if (!Number.isInteger(parsed) || parsed <= 0) {
        throw new Error(`${name} must be a positive integer; got "${raw}"`);
    }
    return parsed;
}

const engineCores = parseOptionalPositiveIntEnv('EVB_OCR_QUALITY_CORES');
const engineMemoryMb = parseOptionalPositiveIntEnv('EVB_OCR_QUALITY_MEMORY_MB');

let pdftotextResolutionError = null;
let pdftotext = null;
try {
    pdftotext = resolveExternalPdfOracle('pdftotext', { required: false });
} catch (error) {
    pdftotextResolutionError = error instanceof Error ? error.message : String(error);
}

const required = process.env.EVB_OCR_QUALITY_REQUIRED === '1';
const degradedOptIn = required || process.env.EVB_OCR_QUALITY_DEGRADED === '1';
const tessdataDirectory = process.env.EVB_TESSDATA_PATH ?? join(repositoryRoot, 'resources', 'tesseract', 'tessdata');
const fontPath = join(repositoryRoot, 'tests', 'fixtures', 'fonts', 'liberation-sans', 'LiberationSans-Regular.ttf');
const scratchRoot = join(repositoryRoot, '.devkit', 'tmp');
let workDirectory = '';

// MLOCR-02/03 measure what users get: the popup defaults, or its Poor scan
// profile when EVB_OCR_QUALITY_OPTIONS=poor-scan.
const recognitionPreset = process.env.EVB_OCR_QUALITY_OPTIONS ?? 'defaults';
let recognitionOptions;
let engineBinaryPath;
let engineProof;
let viewerEngineServer = null;

function describeProbeError(error) {
    if (error instanceof Error) {
        return error.message;
    }
    return String(error);
}

async function extractViewerPageText(pdfPath, pageNumbers, purpose = 'visible-search') {
    const viewerScratch = await mkdtemp(join(workDirectory, 'viewer-text-'));
    try {
        return await extractViewerPageTexts({
            pdfPath,
            scratchDir: viewerScratch,
            server: viewerEngineServer,
            binaryPath: engineBinaryPath,
            pageNumbers,
            purpose,
        });
    } finally {
        await rm(viewerScratch, { recursive: true, force: true });
    }
}

async function extractPopplerPageText(pdfPath) {
    const { stdout } = await execFileAsync(pdftotext, [pdfPath, '-'], {
        maxBuffer: 128 * 1024 * 1024,
        timeout: 30_000,
    });
    const pages = stdout.split('\f');
    if (pages.at(-1) === '') {
        pages.pop();
    }
    return pages;
}

/**
 * Execute one real `evb-engine` OCR job on a real PDF and read both its
 * checkpoint files (`scratch/<identity>/page-{n}.json`) and its real PDF output.
 */
async function runEngineOcrDocument({ sourcePdfPath, pages, renderDpi, options, scratchDir, requireEarlyPrintModels = false }) {
    await mkdir(scratchDir, { recursive: true });
    const requiredLanguages = pages.flatMap((page) => page.languages);
    const { models, modelPaths, missingModels } = resolveOcrJobModelInputs({
        tessdataDirectory,
        requiredLanguages,
        requireEarlyPrintModels,
        includeAvailableEarlyPrintModels: true,
    });
    if (missingModels.length > 0) {
        throw new Error(`Missing OCR model(s) in ${tessdataDirectory}: ${missingModels.join(', ')}`);
    }
    const request = buildOcrJobRequest({
        sourcePdfPath,
        scratchDir,
        pages: {
            kind: 'pages',
            pages: pages.map((page) => ({
                pageNumber: page.pageNumber,
                languages: page.languages,
            })),
        },
        models,
        modelPaths,
        renderDpi,
        recognitionOptions: options,
        supersessionPolicy: 'replace-all',
        replaceAllAcknowledged: true,
        cores: engineCores,
        memoryMb: engineMemoryMb,
    });

    const startedAt = process.hrtime.bigint();
    const { result, progressEvents } = await runEvbEngineJob(engineBinaryPath, request);
    const runtimeMs = Number(process.hrtime.bigint() - startedAt) / 1_000_000;
    if (result.kind !== 'ocr') {
        throw new Error(`Expected evb-engine ocr result, got ${result.kind}`);
    }
    const report = result.report;
    const { checkpointDirectory, checkpoints } = await readOcrCheckpoints(scratchDir, result.output);
    const outputPdfPath = result.output ? join(scratchDir, result.output) : null;
    if (report.outcome === 'written') {
        if (!outputPdfPath || !existsSync(outputPdfPath)) {
            throw new Error(`evb-engine OCR reported outcome="written" without a readable output PDF in ${scratchDir}`);
        }
        if (typeof report.resultSha256 === 'string') {
            const actualSha = (await hashFileWithSize(outputPdfPath)).sha256;
            if (actualSha !== report.resultSha256) {
                throw new Error(`evb-engine OCR output SHA-256 mismatch: expected ${report.resultSha256}, got ${actualSha}`);
            }
        }
    }
    return {
        report,
        outputPdfPath,
        checkpointDirectory,
        checkpoints,
        runtimeMs,
        progressEvents,
        models,
    };
}

/**
 * Run a single-page real-PDF OCR job and return checkpoint measurements,
 * real searchable PDF path (or unmodified source PDF when no text was recognized),
 * and box/confidence quality checks.
 */
async function runEngineSinglePageCase({
    sourcePdfPath,
    languages,
    dpi,
    options,
    scratchDir,
    expectNonEmpty = true,
    requireEarlyPrintModels = false,
}) {
    const job = await runEngineOcrDocument({
        sourcePdfPath,
        pages: [{ pageNumber: 1, languages }],
        renderDpi: dpi,
        options,
        scratchDir,
        requireEarlyPrintModels,
    });
    const { report, checkpoints, outputPdfPath, runtimeMs, models } = job;
    const allowedOutcomes = expectNonEmpty ? ['written'] : ['no-text-recognized', 'written'];
    if (!allowedOutcomes.includes(report.outcome)) {
        const detail = Array.isArray(report.errors) && report.errors.length > 0 ? `: ${report.errors.join('; ')}` : '';
        throw new Error(`evb-engine OCR failed with outcome="${report.outcome}"${detail}`);
    }
    const checkpoint = checkpoints.get(1);
    if (!checkpoint) {
        throw new Error(`evb-engine OCR did not write page-1.json checkpoint in ${scratchDir}`);
    }
    const measured = extractPageOcrMeasurement({
        pageNumber: 1,
        checkpoint,
        report,
        preprocessingMode: options.preprocessingMode,
    });
    const checkpointQuality = evaluateCheckpointWordQuality({
        layer: checkpoint.layer,
        text: checkpoint.text,
        words: checkpoint.words,
        meanConfidence: checkpoint.meanConfidence,
        expectNonEmpty,
    });
    const searchablePdfPath = outputPdfPath ?? sourcePdfPath;
    return {
        ...measured,
        report,
        checkpoint,
        checkpointQuality,
        searchablePdfPath,
        outputPdfPath,
        runtimeMs,
        models,
    };
}

function aggregateQuality(samples) {
    const result = {
        sampleCount: samples.length,
        faithful: {
            cerNumerator: 0,
            cerDenominator: 0,
            werNumerator: 0,
            werDenominator: 0,
        },
        compatibility: {
            cerNumerator: 0,
            cerDenominator: 0,
            werNumerator: 0,
            werDenominator: 0,
        },
        marks: {
            expected: 0,
            actual: 0,
            missing: 0,
            extra: 0,
        },
    };
    for (const sample of samples) {
        const metrics = measureOcrQuality(sample.expected, sample.actual);
        for (const key of ['faithful', 'compatibility']) {
            result[key].cerNumerator += metrics[key].cer * metrics[key].denominator.cer;
            result[key].cerDenominator += metrics[key].denominator.cer;
            result[key].werNumerator += metrics[key].wer * metrics[key].denominator.wer;
            result[key].werDenominator += metrics[key].denominator.wer;
        }
        const marks = measureUnicodeMarks(sample.expected, sample.actual);
        result.marks.expected += marks.expected;
        result.marks.actual += marks.actual;
        result.marks.missing += marks.missing;
        result.marks.extra += marks.extra;
    }
    return Object.fromEntries(
        ['faithful', 'compatibility']
            .map((key) => [
                key,
                {
                    cer: result[key].cerDenominator === 0 ? 0 : result[key].cerNumerator / result[key].cerDenominator,
                    wer: result[key].werDenominator === 0 ? 0 : result[key].werNumerator / result[key].werDenominator,
                    denominator: {
                        cer: result[key].cerDenominator,
                        wer: result[key].werDenominator,
                    },
                },
            ])
            .concat([
                [
                    'marks',
                    {
                        ...result.marks,
                        retainedRatio:
                            result.marks.expected === 0
                                ? result.marks.actual === 0
                                    ? 1
                                    : 0
                                : Math.min(result.marks.expected, result.marks.actual) / result.marks.expected,
                    },
                ],
            ]),
    );
}

export const OCR_MEASUREMENT_STAGES = Object.freeze({
    rawOcr: 'checkpoint-layer-text',
    wordCount: 'checkpoint-candidate-words',
    meanConfidence: 'checkpoint-candidate-words',
    viewerText: 'searchable-pdf-viewer-text',
    popplerText: 'searchable-pdf-poppler-text',
});

const SINGLE_PAGE_MEASUREMENT_STAGES = Object.freeze({
    rawOcr: 'checkpoint-layer-text',
    wordCount: 'checkpoint-layer-words',
    checkpointWordCount: 'checkpoint-candidate-words',
    meanConfidence: 'checkpoint-candidate-words',
    viewerText: 'searchable-pdf-viewer-text',
    popplerText: 'searchable-pdf-poppler-text',
});

export function scoreCleanLanguageSamples(manifest, checkpoints, viewerPages, popplerPages) {
    const byLanguage = new Map(
        LANGUAGE_CODES.map((code) => [
            code,
            {
                language: code,
                sampleCount: 0,
                invalidFixtureCount: 0,
                coverageGaps: [],
                rawOcr: [],
                viewerText: [],
                popplerText: [],
                confidences: [],
                wordCount: 0,
                checkpointFailures: [],
            },
        ]),
    );
    for (const page of manifest.pages) {
        if (page.kind !== 'language') {
            continue;
        }
        const language = byLanguage.get(page.language);
        if (!page.coverage.valid) {
            language.invalidFixtureCount += 1;
            language.coverageGaps.push({
                pageId: page.id,
                missingGlyphs: page.coverage.missingGlyphs,
            });
            continue;
        }
        language.sampleCount += 1;
        const checkpoint = checkpoints.get(page.pageNumber);
        if (!checkpoint) {
            language.checkpointFailures.push(`page ${page.pageNumber} (${page.id}): missing checkpoint`);
        } else {
            const integrity = evaluateCheckpointWordQuality({
                layer: checkpoint.layer,
                text: checkpoint.text,
                words: checkpoint.words,
                meanConfidence: checkpoint.meanConfidence,
                expectNonEmpty: true,
            });
            language.wordCount += integrity.wordCount;
            if (integrity.meanConfidence !== null) {
                language.confidences.push(integrity.meanConfidence);
            }
            for (const failure of integrity.failures) {
                language.checkpointFailures.push(`page ${page.pageNumber} (${page.id}): ${failure}`);
            }
        }
        language.rawOcr.push({
            expected: page.text,
            actual: checkpoint?.text ?? '',
        });
        language.viewerText.push({
            expected: page.text,
            actual: viewerPages[page.pageNumber - 1] ?? '',
        });
        language.popplerText.push({
            expected: page.text,
            actual: popplerPages[page.pageNumber - 1] ?? '',
        });
    }
    return [...byLanguage.values()].map((language) => {
        const scores = {
            rawOcr: aggregateQuality(language.rawOcr),
            viewerText: aggregateQuality(language.viewerText),
            popplerText: aggregateQuality(language.popplerText),
        };
        const recognitionDefects = ['rawOcr', 'viewerText', 'popplerText'].filter(
            (extractor) => language[extractor].length > 0 && (scores[extractor].faithful.cer > 0 || scores[extractor].faithful.wer > 0),
        );
        const meanConfidence =
            language.confidences.length === 0
                ? null
                : language.confidences.reduce((sum, value) => sum + value, 0) / language.confidences.length;
        return {
            language: language.language,
            sampleCount: language.sampleCount,
            invalidFixtureCount: language.invalidFixtureCount,
            coverageGaps: language.coverageGaps,
            wordCount: language.wordCount,
            meanConfidence,
            checkpointFailures: language.checkpointFailures,
            measurementStages: OCR_MEASUREMENT_STAGES,
            scores,
            recognitionDefects,
            failures: [...recognitionDefects.map((extractor) => `${extractor} faithful score is non-zero`), ...language.checkpointFailures],
        };
    });
}

async function directoryBytes(directory) {
    let total = 0;
    for (const entry of await readdir(directory, { withFileTypes: true })) {
        const path = join(directory, entry.name);
        if (entry.isDirectory()) {
            total += await directoryBytes(path);
        } else {
            total += (await stat(path)).size;
        }
    }
    return total;
}

function polygonIntersectionOverUnion(first, second) {
    const left = Math.max(first.x, second.x);
    const top = Math.max(first.y, second.y);
    const right = Math.min(first.x + first.width, second.x + second.width);
    const bottom = Math.min(first.y + first.height, second.y + second.height);
    const intersection = Math.max(0, right - left) * Math.max(0, bottom - top);
    const firstArea = first.width * first.height;
    const secondArea = second.width * second.height;
    return intersection / Math.max(1, firstArea + secondArea - intersection);
}

function tokenOverlap(first, second) {
    const firstTokens = new Set(first.toLocaleLowerCase('und').match(/[\p{L}\p{M}\p{N}]+/gu) ?? []);
    const secondTokens = new Set(second.toLocaleLowerCase('und').match(/[\p{L}\p{M}\p{N}]+/gu) ?? []);
    if (firstTokens.size === 0 || secondTokens.size === 0) {
        return 0;
    }
    let intersection = 0;
    for (const token of firstTokens) {
        if (secondTokens.has(token)) {
            intersection += 1;
        }
    }
    return intersection / Math.max(firstTokens.size, secondTokens.size);
}

function referenceLines(page) {
    return page.blocks.flatMap((block) =>
        block.lines.map((line) => ({
            ...line,
            blockId: block.id,
            language: block.language,
            role: block.role,
        })),
    );
}

function emittedRegions(words) {
    const regions = [];
    for (const word of words) {
        const polygon = {
            x: word.x,
            y: word.y,
            width: word.width,
            height: word.height,
        };
        const centerY = polygon.y + polygon.height / 2;
        const previous = regions.at(-1);
        if (!previous || Math.abs(centerY - previous.centerY) > Math.max(polygon.height, previous.polygon.height) * 0.75) {
            regions.push({
                text: word.text,
                polygon,
                centerY,
                words: [word],
            });
            continue;
        }
        previous.text = `${previous.text} ${word.text}`;
        previous.words.push(word);
        const right = Math.max(previous.polygon.x + previous.polygon.width, polygon.x + polygon.width);
        const bottom = Math.max(previous.polygon.y + previous.polygon.height, polygon.y + polygon.height);
        previous.polygon = {
            x: Math.min(previous.polygon.x, polygon.x),
            y: Math.min(previous.polygon.y, polygon.y),
            width: right - Math.min(previous.polygon.x, polygon.x),
            height: bottom - Math.min(previous.polygon.y, polygon.y),
        };
        previous.centerY = previous.polygon.y + previous.polygon.height / 2;
    }
    return regions;
}

function evaluatePageOutput(page, result, viewerText, searchablePdfText, transformedPage) {
    const expected = page.text ?? '';
    const raw = measureOcrQuality(expected, result.text);
    const viewer = measureOcrQuality(expected, viewerText);
    const searchablePdf = measureOcrQuality(expected, searchablePdfText);
    const marks = measureUnicodeMarks(expected, result.text);
    const expectedLines = referenceLines(transformedPage);
    const predictedRegions = emittedRegions(result.words ?? []);
    const usedReferences = new Set();
    const matches = [];
    for (const predicted of predictedRegions) {
        let best = null;
        expectedLines.forEach((reference, index) => {
            if (usedReferences.has(index)) {
                return;
            }
            const geometry = polygonIntersectionOverUnion(predicted.polygon, reference.polygon);
            const text = tokenOverlap(predicted.text, reference.text);
            const score = geometry * 0.65 + text * 0.35;
            if (!best || score > best.score) {
                best = {
                    index,
                    geometry,
                    text,
                    score,
                };
            }
        });
        if (best && (best.geometry >= 0.05 || best.text >= 0.25)) {
            usedReferences.add(best.index);
            matches.push({
                predicted,
                referenceIndex: best.index,
                geometry: best.geometry,
            });
        }
    }
    const unmatchedReferenceRegions = expectedLines.length - matches.length;
    const extraPredictedRegions = predictedRegions.length - matches.length;
    const orderIndexes = matches.map((match) => match.referenceIndex);
    let orderFailureCount = 0;
    if (!page.readingOrderAmbiguous) {
        for (let left = 0; left < orderIndexes.length; left += 1) {
            for (let right = left + 1; right < orderIndexes.length; right += 1) {
                if (orderIndexes[left] > orderIndexes[right]) {
                    orderFailureCount += 1;
                }
            }
        }
    }
    const actualLines = result.text
        .split(/\r?\n/gu)
        .map((line) => line.trim())
        .filter(Boolean);
    const availableExpectedLines = expectedLines.map((line) => line.text);
    const usedActualLines = new Set();
    let missingLineCount = 0;
    for (const expectedLine of availableExpectedLines) {
        let bestIndex = -1;
        let bestScore = 0;
        actualLines.forEach((actualLine, index) => {
            if (usedActualLines.has(index)) {
                return;
            }
            const score = tokenOverlap(expectedLine, actualLine);
            if (score > bestScore) {
                bestScore = score;
                bestIndex = index;
            }
        });
        if (bestIndex >= 0 && bestScore >= 0.25) {
            usedActualLines.add(bestIndex);
        } else {
            missingLineCount += 1;
        }
    }
    let duplicateLineCount = 0;
    for (const [index, actualLine] of actualLines.entries()) {
        if (usedActualLines.has(index)) {
            continue;
        }
        if (availableExpectedLines.some((expectedLine) => tokenOverlap(expectedLine, actualLine) >= 0.25)) {
            duplicateLineCount += 1;
        }
    }
    const criticalTokens = page.criticalTokens ?? [];
    const missingCriticalTokens = criticalTokens.filter(
        (token) =>
            !retainsFaithfulCriticalToken(result.text, token) ||
            !retainsFaithfulCriticalToken(viewerText, token) ||
            !retainsFaithfulCriticalToken(searchablePdfText, token),
    );
    return {
        rawOcr: raw,
        viewerText: viewer,
        searchablePdf,
        marks,
        criticalTokenCount: criticalTokens.length,
        missingCriticalTokens,
        missingLineCount,
        duplicateLineCount,
        geometry: {
            referenceRegionCount: expectedLines.length,
            predictedRegionCount: predictedRegions.length,
            matchedRegionCount: matches.length,
            unmatchedReferenceRegions,
            extraPredictedRegions,
            meanIntersectionOverUnion:
                matches.length === 0
                    ? expectedLines.length === 0
                        ? 1
                        : 0
                    : matches.reduce((sum, match) => sum + match.geometry, 0) / matches.length,
        },
        order: {
            ambiguous: page.readingOrderAmbiguous,
            excludedFromAcceptance: page.readingOrderAmbiguous,
            failureCount: orderFailureCount,
            emittedRegionOrder: orderIndexes,
        },
    };
}

function summarizeDegradedEntries(entries) {
    const groups = new Map();
    for (const entry of entries) {
        const key = `${entry.profileId}|${entry.severity}|${entry.language}`;
        const group = groups.get(key) ?? {
            profileId: entry.profileId,
            severity: entry.severity,
            language: entry.language,
            entries: [],
        };
        group.entries.push(entry);
        groups.set(key, group);
    }
    return [...groups.values()].map((group) => {
        const rawEntries = group.entries.map((entry) => ({
            expected: entry.expected,
            actual: entry.rawActual,
        }));
        const pdfEntries = group.entries.map((entry) => ({
            expected: entry.expected,
            actual: entry.pdfActual,
        }));
        const viewerEntries = group.entries.map((entry) => ({
            expected: entry.expected,
            actual: entry.viewerActual,
        }));
        const rawCharacterWeighted = aggregateQuality(rawEntries);
        const viewerCharacterWeighted = aggregateQuality(viewerEntries);
        const pdfCharacterWeighted = aggregateQuality(pdfEntries);
        const rawMacro = {
            cer: group.entries.reduce((sum, entry) => sum + entry.evaluation.rawOcr.faithful.cer, 0) / group.entries.length,
            wer: group.entries.reduce((sum, entry) => sum + entry.evaluation.rawOcr.faithful.wer, 0) / group.entries.length,
        };
        const pdfMacro = {
            cer: group.entries.reduce((sum, entry) => sum + entry.evaluation.searchablePdf.faithful.cer, 0) / group.entries.length,
            wer: group.entries.reduce((sum, entry) => sum + entry.evaluation.searchablePdf.faithful.wer, 0) / group.entries.length,
        };
        const viewerMacro = {
            cer: group.entries.reduce((sum, entry) => sum + entry.evaluation.viewerText.faithful.cer, 0) / group.entries.length,
            wer: group.entries.reduce((sum, entry) => sum + entry.evaluation.viewerText.faithful.wer, 0) / group.entries.length,
        };
        const confidences = group.entries.map((entry) => entry.meanConfidence).filter((value) => typeof value === 'number');
        return {
            profileId: group.profileId,
            severity: group.severity,
            language: group.language,
            sampleCount: group.entries.length,
            acceptanceEligible: group.entries.every((entry) => entry.acceptanceEligible),
            purpose: group.entries[0].purpose,
            meanConfidence: confidences.length === 0 ? null : confidences.reduce((sum, value) => sum + value, 0) / confidences.length,
            rawOcr: {
                macro: rawMacro,
                characterWeighted: rawCharacterWeighted,
            },
            viewerText: {
                macro: viewerMacro,
                characterWeighted: viewerCharacterWeighted,
            },
            searchablePdf: {
                macro: pdfMacro,
                characterWeighted: pdfCharacterWeighted,
            },
            marks: group.entries.reduce(
                (summary, entry) => {
                    summary.expected += entry.evaluation.marks.expected;
                    summary.actual += entry.evaluation.marks.actual;
                    summary.missing += entry.evaluation.marks.missing;
                    summary.extra += entry.evaluation.marks.extra;
                    return summary;
                },
                {
                    expected: 0,
                    actual: 0,
                    missing: 0,
                    extra: 0,
                },
            ),
            criticalTokens: {
                expected: group.entries.reduce((sum, entry) => sum + entry.evaluation.criticalTokenCount, 0),
                missing: group.entries.reduce((sum, entry) => sum + entry.evaluation.missingCriticalTokens.length, 0),
            },
            criticalNumbers: {
                expected: group.entries.reduce((sum, entry) => sum + entry.evaluation.criticalTokenCount, 0),
                missing: group.entries.reduce((sum, entry) => sum + entry.evaluation.missingCriticalTokens.length, 0),
            },
            completeness: {
                missingLines: group.entries.reduce((sum, entry) => sum + entry.evaluation.missingLineCount, 0),
                duplicateLines: group.entries.reduce((sum, entry) => sum + entry.evaluation.duplicateLineCount, 0),
                unmatchedReferenceRegions: group.entries.reduce(
                    (sum, entry) => sum + entry.evaluation.geometry.unmatchedReferenceRegions,
                    0,
                ),
                extraPredictedRegions: group.entries.reduce((sum, entry) => sum + entry.evaluation.geometry.extraPredictedRegions, 0),
            },
            geometry: {
                meanIntersectionOverUnion:
                    group.entries.reduce((sum, entry) => sum + entry.evaluation.geometry.meanIntersectionOverUnion, 0) /
                    group.entries.length,
            },
            order: {
                ambiguousPages: group.entries.filter((entry) => entry.evaluation.order.ambiguous).length,
                failures: group.entries.reduce((sum, entry) => sum + entry.evaluation.order.failureCount, 0),
            },
            resources: {
                runtimeMs: {
                    mean: group.entries.reduce((sum, entry) => sum + entry.runtimeMs, 0) / group.entries.length,
                    max: Math.max(...group.entries.map((entry) => entry.runtimeMs)),
                },
                peakRssBytes: Math.max(...group.entries.map((entry) => entry.peakRssBytes)),
                scratchBytes: Math.max(...group.entries.map((entry) => entry.scratchBytes)),
            },
        };
    });
}

async function runMeasuredDegradedCase({
    page,
    profile,
    cleanRaster,
    cleanImageSha256,
    transformedPage,
    outputDirectory,
    selectedLanguage,
}) {
    const { raster, realized } = await realizeOcrQualityProfile({
        cleanRaster,
        profile,
    });
    const caseDirectory = join(outputDirectory, `${page.id}__${profile.id}`);
    await mkdir(caseDirectory, { recursive: true });
    const sourcePdfPath = join(caseDirectory, 'degraded-input.pdf');
    await createLosslessRasterPdf({
        raster,
        dpi: realized.dpi,
        outputPath: sourcePdfPath,
        format: 'png',
    });
    const scratchDir = join(caseDirectory, 'scratch');
    const languages = selectedLanguage.split('+').filter(Boolean);
    const isControl = Boolean(page.control);

    const memorySamples = [process.memoryUsage().rss];
    const memoryMonitor = setInterval(() => {
        memorySamples.push(process.memoryUsage().rss);
    }, 25);
    const startedAt = process.hrtime.bigint();
    let result;
    try {
        result = await runEngineSinglePageCase({
            sourcePdfPath,
            languages,
            dpi: realized.dpi,
            options: recognitionOptions,
            scratchDir,
            expectNonEmpty: !isControl,
        });
    } finally {
        clearInterval(memoryMonitor);
        memorySamples.push(process.memoryUsage().rss);
    }
    const runtimeMs = Number(process.hrtime.bigint() - startedAt) / 1_000_000;
    const searchablePdfText = (
        await execFileAsync(pdftotext, [result.searchablePdfPath, '-'], {
            maxBuffer: 16 * 1024 * 1024,
            timeout: 30_000,
        })
    ).stdout;
    const viewerText = (await extractViewerPageText(result.searchablePdfPath, [1]))[0] ?? '';
    const transformed = transformPageGeometry(page, realized.affine);
    const evaluation = evaluatePageOutput(page, result, viewerText, searchablePdfText, transformedPage ?? transformed);
    const scratchBytes = await directoryBytes(caseDirectory);
    const resourceUsage = process.resourceUsage();
    const peakRssBytes = Math.max(...memorySamples, resourceUsage.maxRSS * 1024);
    return {
        pageId: page.id,
        sourceDocumentId: page.sourceDocumentId,
        cohortId: page.cohortId,
        split: page.split,
        profileId: profile.id,
        severity: profile.severity,
        purpose: profile.purpose,
        acceptanceEligible: profile.acceptanceEligible,
        language: page.language,
        selectedLanguages: page.selectedLanguages ?? [page.language],
        productionLanguage: selectedLanguage,
        expected: page.text,
        rawActual: result.text,
        viewerActual: viewerText,
        pdfActual: searchablePdfText,
        cleanImageSha256,
        realized,
        imageSha256: realized.imageSha256,
        evaluation,
        checkpointQuality: result.checkpointQuality,
        meanConfidence: result.meanConfidence,
        runtimeMs,
        peakRssBytes,
        scratchBytes,
        preprocessing: result.preprocessing,
        wordCount: result.wordCount,
    };
}

function selectDegradedPages(manifest) {
    return manifest.pages.filter(
        (page) =>
            (page.kind === 'language' && page.evaluationEligible && page.coverage.valid) ||
            (page.kind === 'mixed' && page.evaluationEligible && page.coverage.valid) ||
            page.control === 'blank' ||
            page.control === 'image-only',
    );
}

async function runDegradedLanguageBenchmark({ fixture }) {
    const profileById = new Map(DEGRADATION_PROFILES.map((profile) => [profile.id, profile]));
    const cleanProfile = profileById.get('clean-300dpi');
    if (!cleanProfile) {
        throw new Error('MLOCR-03 clean control profile is missing');
    }
    const pageImages = new Map(fixture.pageImages.map((entry) => [entry.page.id, entry.raster]));
    const pages = selectDegradedPages(fixture.manifest);
    const outputDirectory = join(workDirectory, 'ocr-language-quality-degraded');
    const cleanImageHashes = new Map();
    const entries = [];
    const profiles = DEGRADATION_PROFILES;
    const selectedLanguagesByPage = new Map();
    for (const page of pages) {
        const cleanRaster = pageImages.get(page.id);
        if (!cleanRaster) {
            throw new Error(`Missing clean counterpart for ${page.id}`);
        }
        const clean = await realizeOcrQualityProfile({
            cleanRaster,
            profile: cleanProfile,
        });
        cleanImageHashes.set(page.id, clean.realized.imageSha256);
    }
    for (const profile of profiles) {
        for (const page of pages) {
            const cleanRaster = pageImages.get(page.id);
            if (!cleanRaster || !page.coverage.valid) {
                continue;
            }
            const selectedLanguage = page.control
                ? 'eng'
                : (page.selectedLanguages?.length > 0 ? page.selectedLanguages : [page.language]).join('+');
            const priorLanguages = selectedLanguagesByPage.get(page.id);
            if (priorLanguages !== undefined && priorLanguages !== selectedLanguage) {
                throw new Error(`Selected languages changed across profiles for ${page.id}`);
            }
            selectedLanguagesByPage.set(page.id, selectedLanguage);
            const entry = await runMeasuredDegradedCase({
                page,
                profile,
                cleanRaster,
                cleanImageSha256: cleanImageHashes.get(page.id),
                outputDirectory,
                selectedLanguage,
            });
            entries.push(entry);
            process.stdout.write(
                `MLOCR-03 ${profile.id} ${page.id}: rawOcr[${SINGLE_PAGE_MEASUREMENT_STAGES.rawOcr}] CER=${entry.evaluation.rawOcr.faithful.cer.toFixed(4)}, WER=${entry.evaluation.rawOcr.faithful.wer.toFixed(4)}, meanConf[${SINGLE_PAGE_MEASUREMENT_STAGES.meanConfidence}]=${entry.meanConfidence === null ? 'n/a' : entry.meanConfidence.toFixed(1)}, missingLines=${entry.evaluation.missingLineCount}, duplicateLines=${entry.evaluation.duplicateLineCount}, unmatchedRegions=${entry.evaluation.geometry.unmatchedReferenceRegions}, extraRegions=${entry.evaluation.geometry.extraPredictedRegions}, orderFailures=${entry.evaluation.order.failureCount}, runtimeMs=${entry.runtimeMs.toFixed(1)}\n`,
            );
        }
    }
    return {
        status: 'complete',
        benchmark: 'MLOCR-03',
        pdfStage: 'evb-engine-ocr-searchable-pdf',
        measurementStages: SINGLE_PAGE_MEASUREMENT_STAGES,
        engine: engineProof,
        runtimeStage: 'evb-engine-full-ocr-job',
        recognitionOptions,
        frozenPolicy: fixture.manifest.policy,
        frozenDefinition: fixture.manifest.frozen,
        split: fixture.manifest.corpusSplit,
        pageCount: pages.length,
        profileCount: profiles.length,
        cleanCounterparts: Object.fromEntries(cleanImageHashes),
        imageHashes: entries.map((entry) => ({
            pageId: entry.pageId,
            profileId: entry.profileId,
            cleanImageSha256: entry.cleanImageSha256,
            degradedImageSha256: entry.imageSha256,
            realized: entry.realized,
        })),
        pages: entries.map((entry) => ({
            pageId: entry.pageId,
            sourceDocumentId: entry.sourceDocumentId,
            cohortId: entry.cohortId,
            split: entry.split,
            profileId: entry.profileId,
            severity: entry.severity,
            purpose: entry.purpose,
            acceptanceEligible: entry.acceptanceEligible,
            language: entry.language,
            selectedLanguages: entry.selectedLanguages,
            evaluation: entry.evaluation,
            checkpointQuality: entry.checkpointQuality,
            meanConfidence: entry.meanConfidence,
            runtimeMs: entry.runtimeMs,
            peakRssBytes: entry.peakRssBytes,
            scratchBytes: entry.scratchBytes,
            preprocessing: entry.preprocessing,
            wordCount: entry.wordCount,
        })),
        summaries: summarizeDegradedEntries(entries),
    };
}

async function runCleanLanguageBenchmark() {
    const fixtureDirectory = join(workDirectory, 'ocr-language-quality');
    const fixture = await generateOcrLanguageQualityFixture({
        repositoryRoot,
        outputDirectory: fixtureDirectory,
    });
    const engineScratch = join(fixtureDirectory, 'engine-scratch');
    await mkdir(engineScratch, { recursive: true });
    const sourcePdfPath = join(fixtureDirectory, 'source.pdf');
    await copyFile(fixture.pdfPath, sourcePdfPath);
    const sourceText = await execFileAsync(pdftotext, [sourcePdfPath, '-'], { timeout: 30_000 });
    if (sourceText.stdout.replace(/\f/gu, '').trim() !== '') {
        throw new Error('MLOCR-02 source PDF contains extractable text');
    }
    const cleanPages = fixture.manifest.pages.filter((page) => page.kind === 'language');
    // Run every clean language page through a single real evb-engine OCR job on the frozen PDF.
    const job = await runEngineOcrDocument({
        sourcePdfPath,
        pages: cleanPages.map((page) => ({
            pageNumber: page.pageNumber,
            languages: [page.language],
        })),
        renderDpi: PAGE_DPI,
        options: recognitionOptions,
        scratchDir: engineScratch,
    });
    if (job.report.outcome !== 'written' || !job.outputPdfPath) {
        throw new Error(`MLOCR-02 evb-engine OCR failed (${job.report.outcome}): ${(job.report.errors ?? []).join('; ')}`);
    }
    const viewerPages = await extractViewerPageText(job.outputPdfPath);
    const popplerPages = await extractPopplerPageText(job.outputPdfPath);
    const languages = scoreCleanLanguageSamples(fixture.manifest, job.checkpoints, viewerPages, popplerPages);
    const report = {
        status: 'complete',
        pdfStage: 'evb-engine-ocr-searchable-pdf',
        measurementStages: OCR_MEASUREMENT_STAGES,
        engine: engineProof,
        recognitionOptions,
        fixture: {
            languageCount: languages.length,
            pageCount: cleanPages.length,
            pdfSha256: fixture.manifest.artifact.pdfSha256,
            outputPdfSha256: job.report.resultSha256 ?? (await hashFileWithSize(job.outputPdfPath)).sha256,
            sourceTextEmpty: true,
            physicalPage: fixture.manifest.physicalPage,
            pageOrder: cleanPages.map((page) => page.id),
            rasterSha256ByPage: Object.fromEntries(cleanPages.map((page) => [page.id, page.imageSha256])),
            fontSha256ById: Object.fromEntries(Object.entries(fixture.manifest.fonts).map(([id, font]) => [id, font.sha256])),
            extractorPageCounts: {
                rawOcr: job.checkpoints.size,
                viewerText: viewerPages.length,
                popplerText: popplerPages.length,
            },
        },
        languages,
    };
    process.stdout.write(`MLOCR-02 clean raster report: ${JSON.stringify(report)}\n`);
    return report;
}

// Faithful [CER, WER] ceilings per language and extractor on the MLOCR-02
// clean pages, from the tessdata-v4 run (fixture PDF 0b63c789…, 144 pages).
// Each ceiling is the measured rate rounded up to four decimals; every
// denominator is below 10,000 characters, so no ceiling admits one more error
// than was measured. Lower a ceiling when recognition improves, and raise one
// only with a measured reason in the same change.
const MLOCR_02_BASELINE_MAX_ERRORS = {
    eng: { rawOcr: [0.0002, 0], viewerText: [0.0002, 0], popplerText: [0.0002, 0] },
    fra: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    spa: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0.0002, 0.0026] },
    por: { rawOcr: [0.0006, 0.0038], viewerText: [0.0006, 0.0038], popplerText: [0.0006, 0.0038] },
    ita: { rawOcr: [0.0062, 0], viewerText: [0.0062, 0], popplerText: [0.0062, 0] },
    nld: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    deu: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    pol: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0.0019, 0.0119] },
    ces: { rawOcr: [0.0014, 0], viewerText: [0.0014, 0], popplerText: [0.0014, 0] },
    slk: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    hun: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    ron: { rawOcr: [0.0004, 0.0029], viewerText: [0.0004, 0.0029], popplerText: [0.0004, 0.0029] },
    swe: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    dan: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    nor: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    fin: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0.0422, 0.0505] },
    hrv: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0.0391, 0.0342] },
    ind: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    vie: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    lat: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    tur: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    ell: { rawOcr: [0.0013, 0.0085], viewerText: [0.0013, 0.0085], popplerText: [0.0013, 0.0085] },
    grc: { rawOcr: [0.0012, 0.006], viewerText: [0.0012, 0.006], popplerText: [0.0024, 0.0084] },
    kmr: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0.0043, 0.0183] },
    lit: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    lav: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    isl: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    sqi: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0.0009, 0.0026] },
    rus: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0.0328, 0.0289] },
    ukr: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    bul: { rawOcr: [0.0003, 0.0015], viewerText: [0.0003, 0.0015], popplerText: [0.0003, 0.0015] },
    srp: { rawOcr: [0, 0], viewerText: [0, 0], popplerText: [0, 0] },
    kat: { rawOcr: [0.001, 0.0149], viewerText: [0.001, 0.0149], popplerText: [0.001, 0.0149] },
    ara: { rawOcr: [0.0295, 0.0431], viewerText: [0.0295, 0.0431], popplerText: [0.1082, 0.0728] },
    heb: { rawOcr: [0.0043, 0.0245], viewerText: [0.0043, 0.0245], popplerText: [0.0439, 0.0367] },
    syr: { rawOcr: [0.0015, 0.007], viewerText: [0.0015, 0.007], popplerText: [0.07, 0.007] },
};

// The report keeps every non-zero score in `failures`; the run fails only when
// a page goes unscored, a checkpoint fails box/confidence integrity, the viewer
// text layer reads worse than recognition, or any score rises above its baseline ceiling.
export function formatCleanLanguageSummary(report) {
    const stages = report.measurementStages ?? OCR_MEASUREMENT_STAGES;
    return `MLOCR-02 clean raster passed: ${report.languages.length} languages within baseline (rawOcr=${stages.rawOcr}, wordCount=${stages.wordCount}, meanConfidence=${stages.meanConfidence}, viewerText=${stages.viewerText}, popplerText=${stages.popplerText})`;
}

function assertCleanLanguageReport(report) {
    const pagesPerLanguage = report.fixture.pageCount / LANGUAGE_CODES.length;
    const reportedLanguages = report.languages.map((language) => language.language);
    const failures = [
        ...Object.entries(report.fixture.extractorPageCounts)
            .filter(([, count]) => count !== report.fixture.pageCount)
            .map(([extractor, count]) => `${extractor} read ${count} of ${report.fixture.pageCount} pages`),
        ...reportedLanguages.filter((code) => !Object.hasOwn(MLOCR_02_BASELINE_MAX_ERRORS, code)).map((code) => `${code}: no baseline`),
        ...Object.keys(MLOCR_02_BASELINE_MAX_ERRORS)
            .filter((code) => !reportedLanguages.includes(code))
            .map((code) => `${code}: baseline language was not measured`),
        ...report.languages.flatMap((language) => {
            const { rawOcr, viewerText } = language.scores;
            const ceilings = MLOCR_02_BASELINE_MAX_ERRORS[language.language] ?? {};
            return [
                ...(language.sampleCount === pagesPerLanguage && language.invalidFixtureCount === 0 && language.coverageGaps.length === 0
                    ? []
                    : [
                          `${language.language}: ${language.sampleCount} of ${pagesPerLanguage} pages scored, ${language.coverageGaps.length} with missing glyphs`,
                      ]),
                ...(language.checkpointFailures ?? []).map((failure) => `${language.language}: ${failure}`),
                ...['cer', 'wer']
                    .filter((metric) => viewerText.faithful[metric] > rawOcr.faithful[metric])
                    .map(
                        (metric) =>
                            `${language.language}: viewerText ${metric} ${viewerText.faithful[metric]} exceeds rawOcr ${rawOcr.faithful[metric]}`,
                    ),
                ...Object.entries(ceilings).flatMap(([extractor, [maxCer, maxWer]]) =>
                    Object.entries({ cer: maxCer, wer: maxWer })
                        .filter(([metric, ceiling]) => !(language.scores[extractor].faithful[metric] <= ceiling))
                        .map(
                            ([metric, ceiling]) =>
                                `${language.language}: ${extractor} ${metric} ${language.scores[extractor].faithful[metric]} exceeds baseline ${ceiling}`,
                        ),
                ),
            ];
        }),
    ];
    if (failures.length > 0) {
        throw new Error(`MLOCR-02 clean raster regression:\n${failures.join('\n')}`);
    }
    process.stdout.write(`${formatCleanLanguageSummary(report)}\n`);
}

function summarizeMetricPair(metrics) {
    return {
        faithfulCer: metrics.faithful.cer,
        faithfulWer: metrics.faithful.wer,
        compatibilityCer: metrics.compatibility.cer,
        compatibilityWer: metrics.compatibility.wer,
        cerDenominator: metrics.faithful.denominator.cer,
        werDenominator: metrics.faithful.denominator.wer,
    };
}

async function runEarlyPrintBreviaryCase(caseDirectory) {
    const caseStartedAt = process.hrtime.bigint();
    await mkdir(caseDirectory, { recursive: true });
    const [jpegBytes, transcription] = await Promise.all([readFile(EARLY_PRINT_FIXTURE_IMAGE), readFile(EARLY_PRINT_FIXTURE_GT, 'utf8')]);
    const sourcePdfPath = join(caseDirectory, 'breviary-1677-rubrics.pdf');
    const embedded = await createLosslessRasterPdf({
        raster: jpegBytes,
        dpi: EARLY_PRINT_FIXTURE_DPI,
        outputPath: sourcePdfPath,
        format: 'jpeg',
    });
    const result = await runEngineSinglePageCase({
        sourcePdfPath,
        languages: ['lat'],
        dpi: EARLY_PRINT_FIXTURE_DPI,
        options: recognitionOptions,
        scratchDir: join(caseDirectory, 'scratch'),
        expectNonEmpty: true,
        requireEarlyPrintModels: true,
    });
    const searchablePdfText = (await execFileAsync(pdftotext, [result.searchablePdfPath, '-'], { timeout: 30_000 })).stdout;
    // The transcription keeps printed line-end hyphens. Score the saved text
    // before search joins those words, and check the search result separately.
    const viewerText = (await extractViewerPageText(result.searchablePdfPath, [1], 'ocr-probe'))[0] ?? '';
    const searchText = (await extractViewerPageText(result.searchablePdfPath, [1]))[0] ?? '';
    const { normalizeSearchablePageText } = await tsImport('../packages/pdf-core/pdfSearchAlgorithms.ts', import.meta.url);

    const rawMetrics = measureOcrQuality(transcription, result.text);
    const viewerMetrics = measureOcrQuality(transcription, viewerText);
    const popplerMetrics = measureOcrQuality(transcription, searchablePdfText);
    const rawEarlyPrint = evaluateEarlyPrintReading(transcription, result.text);
    const viewerEarlyPrint = evaluateEarlyPrintReading(transcription, viewerText);
    const popplerEarlyPrint = evaluateEarlyPrintReading(transcription, searchablePdfText);

    const caseFailures = [];
    if (normalizeFaithfulOcrText(searchText) !== normalizeFaithfulOcrText(normalizeSearchablePageText(result.text))) {
        caseFailures.push('visible search text differs from the recognized text after joining line-end hyphenation');
    }
    if (result.diagnostics.some((diagnostic) => diagnostic.code === 'OCR_EARLY_PRINT_UNAVAILABLE')) {
        caseFailures.push('early-print reread reported OCR_EARLY_PRINT_UNAVAILABLE');
    }
    for (const failure of result.checkpointQuality.failures) {
        caseFailures.push(`checkpoint: ${failure}`);
    }
    for (const failure of rawEarlyPrint.failures) {
        caseFailures.push(`rawOcr: ${failure}`);
    }
    for (const failure of viewerEarlyPrint.failures) {
        caseFailures.push(`viewerText: ${failure}`);
    }
    for (const failure of popplerEarlyPrint.failures) {
        caseFailures.push(`popplerText: ${failure}`);
    }
    if (viewerMetrics.faithful.cer > rawMetrics.faithful.cer) {
        caseFailures.push(
            `viewerText faithful CER ${viewerMetrics.faithful.cer.toFixed(4)} exceeds rawOcr ${rawMetrics.faithful.cer.toFixed(4)}`,
        );
    }
    if (viewerMetrics.faithful.wer > rawMetrics.faithful.wer) {
        caseFailures.push(
            `viewerText faithful WER ${viewerMetrics.faithful.wer.toFixed(4)} exceeds rawOcr ${rawMetrics.faithful.wer.toFixed(4)}`,
        );
    }

    const durationMs = Number(process.hrtime.bigint() - caseStartedAt) / 1_000_000;
    return {
        id: 'early-print-breviary-1677',
        kind: 'early-print',
        language: 'lat',
        dpi: EARLY_PRINT_FIXTURE_DPI,
        sourcePdfSha256: embedded.pdfSha256,
        outputPdfSha256: result.report.resultSha256 ?? null,
        preprocessing: result.preprocessing,
        wordCount: result.wordCount,
        meanConfidence: result.meanConfidence,
        checkpointQuality: result.checkpointQuality,
        measurementStages: SINGLE_PAGE_MEASUREMENT_STAGES,
        earlyPrint: {
            rawOcr: rawEarlyPrint,
            viewerText: viewerEarlyPrint,
            popplerText: popplerEarlyPrint,
        },
        durationMs,
        metrics: {
            rawOcr: summarizeMetricPair(rawMetrics),
            viewerText: summarizeMetricPair(viewerMetrics),
            popplerText: summarizeMetricPair(popplerMetrics),
        },
        passed: caseFailures.length === 0,
        failures: caseFailures,
    };
}

async function runSyriacEusebiusCase(caseDirectory) {
    const caseStartedAt = process.hrtime.bigint();
    await mkdir(caseDirectory, { recursive: true });
    const sourcePdfPath = join(caseDirectory, 'eusebius-p40.pdf');
    const converted = await convertDjvuPageToPdf({
        binaryPath: engineBinaryPath,
        djvuPath: SYRIAC_EUSEBIUS_DJVU,
        pageNumber: SYRIAC_EUSEBIUS_PAGE_NUMBER,
        scratchDir: join(caseDirectory, 'djvu-scratch'),
        outputPath: sourcePdfPath,
    });
    const result = await runEngineSinglePageCase({
        sourcePdfPath,
        languages: ['syr'],
        dpi: SYRIAC_EUSEBIUS_DPI,
        options: recognitionOptions,
        scratchDir: join(caseDirectory, 'ocr-scratch'),
        expectNonEmpty: true,
    });
    const searchablePdfText = (await execFileAsync(pdftotext, [result.searchablePdfPath, '-'], { timeout: 30_000 })).stdout;
    const viewerText = (await extractViewerPageText(result.searchablePdfPath, [1]))[0] ?? '';

    const syriacEvaluation = evaluateSyriacHistoricalReading({
        rawText: result.text,
        viewerText,
        popplerText: searchablePdfText,
        meanConfidence: result.meanConfidence,
    });

    const rawVsViewer = measureOcrQuality(result.text, viewerText);
    const rawVsPoppler = measureOcrQuality(result.text, searchablePdfText);
    const caseFailures = [...result.checkpointQuality.failures.map((failure) => `checkpoint: ${failure}`), ...syriacEvaluation.failures];
    const durationMs = Number(process.hrtime.bigint() - caseStartedAt) / 1_000_000;
    return {
        id: 'syriac-eusebius-p40',
        kind: 'syriac-fixture',
        language: 'syr',
        dpi: SYRIAC_EUSEBIUS_DPI,
        sourceDjvuPage: SYRIAC_EUSEBIUS_PAGE_NUMBER,
        sourcePdfSha256: converted.pdfSha256,
        outputPdfSha256: result.report.resultSha256 ?? null,
        preprocessing: result.preprocessing,
        wordCount: result.wordCount,
        meanConfidence: result.meanConfidence,
        checkpointQuality: result.checkpointQuality,
        measurementStages: SINGLE_PAGE_MEASUREMENT_STAGES,
        syriacEvaluation,
        durationMs,
        metrics: {
            rawOcr: summarizeMetricPair(measureOcrQuality(result.text, result.text)),
            viewerText: summarizeMetricPair(rawVsViewer),
            popplerText: summarizeMetricPair(rawVsPoppler),
        },
        passed: caseFailures.length === 0,
        failures: caseFailures,
    };
}

async function probeNativeOcrExecutables() {
    const missing = [];
    const executables = {};

    try {
        const result = await execFileAsync(pdftotext, ['-v'], { timeout: 10_000 });
        const info = {
            name: 'pdftotext',
            binary: pdftotext,
            version: `${result.stdout}\n${result.stderr}`.trim(),
            ...(existsSync(pdftotext)
                ? {
                      sha256: createHash('sha256')
                          .update(await readFile(pdftotext))
                          .digest('hex'),
                  }
                : {}),
        };
        executables.pdftotext = info;
        process.stdout.write(`OCR executable identity: ${JSON.stringify(info)}\n`);
    } catch (error) {
        missing.push(`pdftotext (${pdftotext}): ${describeProbeError(error)}`);
    }

    const engineResolution = resolveEvbEngineBinary(repositoryRoot);
    if (!engineResolution.binaryPath) {
        const target = engineResolution.configuredPath ?? engineResolution.searchedPaths[0];
        missing.push(
            `evb-engine binary is unavailable (${target}); build it with "node scripts/build-native-tool.mjs --tool evb-engine" or set EVB_ENGINE_PATH`,
        );
    } else {
        try {
            const info = await probeEvbEngineBinary(engineResolution.binaryPath);
            executables['evb-engine'] = info;
            engineBinaryPath = engineResolution.binaryPath;
            engineProof = info;
            process.stdout.write(`OCR executable identity: ${JSON.stringify(info)}\n`);
        } catch (error) {
            missing.push(`evb-engine (${engineResolution.binaryPath}): ${describeProbeError(error)}`);
        }
    }

    return { missing, executables };
}

function probeRequiredModels(requestedModels) {
    const { missingModels } = resolveOcrJobModelInputs({
        tessdataDirectory,
        requiredLanguages: requestedModels,
        includeAvailableEarlyPrintModels: false,
    });
    return missingModels.map((language) => `model ${language} is not available in ${tessdataDirectory}`);
}

async function writeReportJsonIfRequested(report) {
    if (!cliOptions.reportJsonPath) {
        return;
    }
    const outputPath = resolve(cliOptions.reportJsonPath);
    await mkdir(dirname(outputPath), { recursive: true });
    await writeFile(outputPath, `${JSON.stringify(report, null, 2)}\n`, 'utf8');
}

async function reportIncomplete(reasons) {
    const payload = {
        schemaVersion: 1,
        mode: cliOptions.mode,
        subset: cliOptions.subset,
        selectedCases: selectedPlan ? selectedPlan.cases.map((entry) => entry.id) : null,
        status: 'incomplete',
        totalDurationMs: Number(process.hrtime.bigint() - runStartedAt) / 1_000_000,
        reasons,
    };
    await writeReportJsonIfRequested(payload);
    process.stdout.write(
        `OCR quality corpus incomplete: ${JSON.stringify({
            status: 'incomplete',
            reasons,
        })}\n`,
    );
    process.exitCode = 2;
}

async function collectSelectedProvenance({
    requiredModels,
    executables,
    selectedFonts,
    usedLegacyFont,
    usedEarlyPrint,
    usedSyriacFixture,
}) {
    const models = {};
    for (const code of requiredModels) {
        const fileName = `${code}.traineddata`;
        const { bytes, sha256 } = await hashFileWithSize(join(tessdataDirectory, fileName));
        models[code] = { file: fileName, bytes, sha256 };
    }
    const fonts = Object.fromEntries(
        Object.entries(selectedFonts).map(([fontId, font]) => [
            fontId,
            {
                file: font.file,
                sha256: font.sha256,
            },
        ]),
    );
    if (usedLegacyFont) {
        const legacyFont = await hashFileWithSize(fontPath);
        fonts.legacyCorpus = {
            file: basename(fontPath),
            sha256: legacyFont.sha256,
        };
    }
    const fixtures = {};
    if (usedEarlyPrint) {
        fixtures.earlyPrintImage = {
            file: basename(EARLY_PRINT_FIXTURE_IMAGE),
            ...(await hashFileWithSize(EARLY_PRINT_FIXTURE_IMAGE)),
        };
        fixtures.earlyPrintGroundTruth = {
            file: basename(EARLY_PRINT_FIXTURE_GT),
            ...(await hashFileWithSize(EARLY_PRINT_FIXTURE_GT)),
        };
    }
    if (usedSyriacFixture) {
        fixtures.syriacEusebiusDjvu = {
            file: basename(SYRIAC_EUSEBIUS_DJVU),
            pageNumber: SYRIAC_EUSEBIUS_PAGE_NUMBER,
            ...(await hashFileWithSize(SYRIAC_EUSEBIUS_DJVU)),
        };
    }
    return {
        tessdataDirectory,
        models,
        engine: engineProof,
        fonts,
        ...(Object.keys(fixtures).length > 0 ? { fixtures } : {}),
        poppler: executables.pdftotext ?? { name: 'pdftotext', binary: pdftotext, version: 'unknown' },
    };
}

async function runSelectedOcrQualityCases({ selection, executables }) {
    const legacyIndexById = new Map(corpus.map((testCase, index) => [testCase.id, { testCase, index }]));
    const fixturePageIds = selection.cases
        .filter((entry) => entry.kind === 'language' || entry.kind === 'mixed' || entry.kind === 'control')
        .map((entry) => entry.id);
    const selectedFixture = await generateSelectedOcrLanguageQualityPages({
        repositoryRoot,
        pageIds: fixturePageIds,
    });
    const fixturePageById = new Map(selectedFixture.pages.map((entry) => [entry.page.id, entry]));
    const usedLegacyFont = selection.cases.some((entry) => entry.kind === 'legacy');
    const usedEarlyPrint = selection.cases.some((entry) => entry.kind === 'early-print');
    const usedSyriacFixture = selection.cases.some((entry) => entry.kind === 'syriac-fixture');

    const provenance = await collectSelectedProvenance({
        requiredModels: selection.requiredModels,
        executables,
        selectedFonts: selectedFixture.fonts,
        usedLegacyFont,
        usedEarlyPrint,
        usedSyriacFixture,
    });

    const caseReports = [];
    const allFailures = [];
    const preprocessingCoverage = new Set();
    let hasLegacyCase = false;

    for (const entry of selection.cases) {
        const caseStartedAt = process.hrtime.bigint();
        const caseDirectory = join(workDirectory, 'selected', entry.id);
        await mkdir(caseDirectory, { recursive: true });

        if (entry.kind === 'early-print') {
            const caseReport = await runEarlyPrintBreviaryCase(caseDirectory);
            caseReports.push(caseReport);
            if (!caseReport.passed) {
                allFailures.push({ id: caseReport.id, failures: caseReport.failures });
            }
            process.stdout.write(
                `[subset] ${caseReport.id}: wordAccuracy=${caseReport.earlyPrint.rawOcr.wordAccuracy.toFixed(4)}, rawOcr[${SINGLE_PAGE_MEASUREMENT_STAGES.rawOcr}] CER=${caseReport.metrics.rawOcr.faithfulCer.toFixed(4)}, viewer[${SINGLE_PAGE_MEASUREMENT_STAGES.viewerText}] CER=${caseReport.metrics.viewerText.faithfulCer.toFixed(4)}, poppler[${SINGLE_PAGE_MEASUREMENT_STAGES.popplerText}] CER=${caseReport.metrics.popplerText.faithfulCer.toFixed(4)}, words[${SINGLE_PAGE_MEASUREMENT_STAGES.wordCount}]=${caseReport.wordCount}, meanConf[${SINGLE_PAGE_MEASUREMENT_STAGES.meanConfidence}]=${caseReport.meanConfidence === null ? 'n/a' : caseReport.meanConfidence.toFixed(1)}, durationMs=${caseReport.durationMs.toFixed(1)}\n`,
            );
            continue;
        }

        if (entry.kind === 'syriac-fixture') {
            const caseReport = await runSyriacEusebiusCase(caseDirectory);
            caseReports.push(caseReport);
            if (!caseReport.passed) {
                allFailures.push({ id: caseReport.id, failures: caseReport.failures });
            }
            process.stdout.write(
                `[subset] ${caseReport.id}: syriacWords=${caseReport.syriacEvaluation.rawSyriacWords}/${caseReport.syriacEvaluation.viewerSyriacWords}/${caseReport.syriacEvaluation.popplerSyriacWords}, meanConf[${SINGLE_PAGE_MEASUREMENT_STAGES.meanConfidence}]=${caseReport.meanConfidence === null ? 'n/a' : caseReport.meanConfidence.toFixed(1)}, words[${SINGLE_PAGE_MEASUREMENT_STAGES.wordCount}]=${caseReport.wordCount}, durationMs=${caseReport.durationMs.toFixed(1)}\n`,
            );
            continue;
        }

        if (entry.kind === 'legacy') {
            const legacy = legacyIndexById.get(entry.id);
            if (!legacy) {
                throw new Error(`Missing legacy OCR quality case: ${entry.id}`);
            }
            hasLegacyCase = true;
            const { testCase, index } = legacy;
            const pngBytes = await renderCorpusImage(testCase, index);
            const sourcePdfPath = join(caseDirectory, `${testCase.id}.pdf`);
            await createLosslessRasterPdf({
                raster: pngBytes,
                dpi: 300,
                outputPath: sourcePdfPath,
                format: 'png',
            });
            const result = await runEngineSinglePageCase({
                sourcePdfPath,
                languages: testCase.language.split('+').filter(Boolean),
                dpi: 300,
                options: POOR_SCAN_OCR_RECOGNITION_OPTIONS,
                scratchDir: join(caseDirectory, 'scratch'),
                expectNonEmpty: true,
            });
            preprocessingCoverage.add(result.preprocessing);
            const { stdout: searchablePdfText } = await execFileAsync(pdftotext, [result.searchablePdfPath, '-'], { timeout: 30_000 });
            const viewerText = (await extractViewerPageText(result.searchablePdfPath, [1]))[0] ?? '';
            const expected = testCase.lines.join('\n');
            const rawMetrics = measureOcrQuality(expected, result.text);
            const viewerMetrics = measureOcrQuality(expected, viewerText);
            const popplerMetrics = measureOcrQuality(expected, searchablePdfText);
            const missingFaithful = testCase.criticalTokens.filter(
                (token) =>
                    !retainsFaithfulCriticalToken(result.text, token) ||
                    !retainsFaithfulCriticalToken(viewerText, token) ||
                    !retainsFaithfulCriticalToken(searchablePdfText, token),
            );
            const missingCompatibility = testCase.criticalTokens.filter(
                (token) =>
                    !retainsCriticalToken(result.text, token) ||
                    !retainsCriticalToken(viewerText, token) ||
                    !retainsCriticalToken(searchablePdfText, token),
            );
            const caseFailures = [];
            if (rawMetrics.faithful.cer > testCase.maxCer) {
                caseFailures.push(`rawOcr faithful CER ${rawMetrics.faithful.cer.toFixed(4)} > ${testCase.maxCer}`);
            }
            if (rawMetrics.faithful.wer > testCase.maxWer) {
                caseFailures.push(`rawOcr faithful WER ${rawMetrics.faithful.wer.toFixed(4)} > ${testCase.maxWer}`);
            }
            if (popplerMetrics.faithful.cer > testCase.maxCer) {
                caseFailures.push(`popplerText faithful CER ${popplerMetrics.faithful.cer.toFixed(4)} > ${testCase.maxCer}`);
            }
            if (popplerMetrics.faithful.wer > testCase.maxWer) {
                caseFailures.push(`popplerText faithful WER ${popplerMetrics.faithful.wer.toFixed(4)} > ${testCase.maxWer}`);
            }
            if (result.wordCount === 0) {
                caseFailures.push('recognized wordCount is 0');
            }
            if (missingFaithful.length > 0) {
                caseFailures.push(`missing critical tokens: ${missingFaithful.join(', ')}`);
            }
            for (const failure of result.checkpointQuality.failures) {
                caseFailures.push(`checkpoint: ${failure}`);
            }
            const durationMs = Number(process.hrtime.bigint() - caseStartedAt) / 1_000_000;
            const caseReport = {
                id: testCase.id,
                kind: 'legacy',
                language: testCase.language,
                dpi: 300,
                preprocessing: result.preprocessing,
                wordCount: result.wordCount,
                meanConfidence: result.meanConfidence,
                checkpointQuality: result.checkpointQuality,
                measurementStages: SINGLE_PAGE_MEASUREMENT_STAGES,
                durationMs,
                metrics: {
                    rawOcr: summarizeMetricPair(rawMetrics),
                    viewerText: summarizeMetricPair(viewerMetrics),
                    popplerText: summarizeMetricPair(popplerMetrics),
                },
                criticalTokens: {
                    expected: testCase.criticalTokens,
                    missingFaithful,
                    missingCompatibility,
                },
                passed: caseFailures.length === 0,
                failures: caseFailures,
            };
            caseReports.push(caseReport);
            if (caseFailures.length > 0) {
                allFailures.push({ id: testCase.id, failures: caseFailures });
            }
            process.stdout.write(
                `[subset] ${testCase.id}: rawOcr[${SINGLE_PAGE_MEASUREMENT_STAGES.rawOcr}] CER=${rawMetrics.faithful.cer.toFixed(4)} WER=${rawMetrics.faithful.wer.toFixed(4)}, viewer[${SINGLE_PAGE_MEASUREMENT_STAGES.viewerText}] CER=${viewerMetrics.faithful.cer.toFixed(4)} WER=${viewerMetrics.faithful.wer.toFixed(4)}, poppler[${SINGLE_PAGE_MEASUREMENT_STAGES.popplerText}] CER=${popplerMetrics.faithful.cer.toFixed(4)} WER=${popplerMetrics.faithful.wer.toFixed(4)}, words[${SINGLE_PAGE_MEASUREMENT_STAGES.wordCount}]=${result.wordCount}, meanConf[${SINGLE_PAGE_MEASUREMENT_STAGES.meanConfidence}]=${result.meanConfidence === null ? 'n/a' : result.meanConfidence.toFixed(1)}, durationMs=${durationMs.toFixed(1)}\n`,
            );
            continue;
        }

        const fixtureEntry = fixturePageById.get(entry.id);
        if (!fixtureEntry) {
            throw new Error(`Missing rendered OCR fixture page: ${entry.id}`);
        }
        const { page, pngRaster, imageSha256 } = fixtureEntry;
        const sourcePdfPath = join(caseDirectory, `${page.id}.pdf`);
        await createLosslessRasterPdf({
            raster: pngRaster,
            dpi: PAGE_DPI,
            outputPath: sourcePdfPath,
            format: 'png',
        });
        const result = await runEngineSinglePageCase({
            sourcePdfPath,
            languages: entry.languages,
            dpi: PAGE_DPI,
            options: recognitionOptions,
            scratchDir: join(caseDirectory, 'scratch'),
            expectNonEmpty: entry.kind !== 'control',
        });
        const { stdout: searchablePdfText } = await execFileAsync(pdftotext, [result.searchablePdfPath, '-'], { timeout: 30_000 });
        const viewerText = (await extractViewerPageText(result.searchablePdfPath, [1]))[0] ?? '';
        const expected = page.text ?? '';
        const rawMetrics = measureOcrQuality(expected, result.text);
        const viewerMetrics = measureOcrQuality(expected, viewerText);
        const popplerMetrics = measureOcrQuality(expected, searchablePdfText);
        const criticalTokens = page.criticalTokens ?? [];
        const missingFaithful = criticalTokens.filter(
            (token) =>
                !retainsFaithfulCriticalToken(result.text, token) ||
                !retainsFaithfulCriticalToken(viewerText, token) ||
                !retainsFaithfulCriticalToken(searchablePdfText, token),
        );
        const missingCompatibility = criticalTokens.filter(
            (token) =>
                !retainsCriticalToken(result.text, token) ||
                !retainsCriticalToken(viewerText, token) ||
                !retainsCriticalToken(searchablePdfText, token),
        );
        const caseFailures = [];
        for (const failure of result.checkpointQuality.failures) {
            caseFailures.push(`checkpoint: ${failure}`);
        }
        if (entry.kind === 'control') {
            if (result.wordCount !== 0) {
                caseFailures.push(`control page hallucinated ${result.wordCount} word(s)`);
            }
            if (result.text.trim() !== '') {
                caseFailures.push('control page emitted non-empty raw OCR text');
            }
            if (viewerText.trim() !== '') {
                caseFailures.push('control page emitted non-empty viewer text');
            }
            if (searchablePdfText.trim() !== '') {
                caseFailures.push('control page emitted non-empty Poppler text');
            }
        } else {
            if (result.wordCount === 0) {
                caseFailures.push('recognized wordCount is 0');
            }
            if (viewerMetrics.faithful.cer > rawMetrics.faithful.cer) {
                caseFailures.push(
                    `viewerText faithful CER ${viewerMetrics.faithful.cer.toFixed(4)} exceeds rawOcr ${rawMetrics.faithful.cer.toFixed(4)}`,
                );
            }
            if (viewerMetrics.faithful.wer > rawMetrics.faithful.wer) {
                caseFailures.push(
                    `viewerText faithful WER ${viewerMetrics.faithful.wer.toFixed(4)} exceeds rawOcr ${rawMetrics.faithful.wer.toFixed(4)}`,
                );
            }
            if (missingFaithful.length > 0) {
                caseFailures.push(`missing critical tokens: ${missingFaithful.join(', ')}`);
            }
            if (entry.kind === 'language') {
                const ceilings = MLOCR_02_BASELINE_MAX_ERRORS[page.language];
                if (ceilings) {
                    const extractorMetrics = {
                        rawOcr: rawMetrics,
                        viewerText: viewerMetrics,
                        popplerText: popplerMetrics,
                    };
                    for (const [extractor, [maxCer, maxWer]] of Object.entries(ceilings)) {
                        const actual = extractorMetrics[extractor].faithful;
                        if (actual.cer > maxCer) {
                            caseFailures.push(`${extractor} faithful CER ${actual.cer.toFixed(4)} exceeds baseline ${maxCer}`);
                        }
                        if (actual.wer > maxWer) {
                            caseFailures.push(`${extractor} faithful WER ${actual.wer.toFixed(4)} exceeds baseline ${maxWer}`);
                        }
                    }
                }
            }
        }
        const durationMs = Number(process.hrtime.bigint() - caseStartedAt) / 1_000_000;
        const caseReport = {
            id: page.id,
            kind: entry.kind,
            language: entry.languageParam,
            dpi: PAGE_DPI,
            imageSha256,
            preprocessing: result.preprocessing,
            wordCount: result.wordCount,
            meanConfidence: result.meanConfidence,
            checkpointQuality: result.checkpointQuality,
            measurementStages: SINGLE_PAGE_MEASUREMENT_STAGES,
            durationMs,
            metrics: {
                rawOcr: summarizeMetricPair(rawMetrics),
                viewerText: summarizeMetricPair(viewerMetrics),
                popplerText: summarizeMetricPair(popplerMetrics),
            },
            criticalTokens: {
                expected: criticalTokens,
                missingFaithful,
                missingCompatibility,
            },
            passed: caseFailures.length === 0,
            failures: caseFailures,
        };
        caseReports.push(caseReport);
        if (caseFailures.length > 0) {
            allFailures.push({ id: page.id, failures: caseFailures });
        }
        process.stdout.write(
            `[subset] ${page.id}: rawOcr[${SINGLE_PAGE_MEASUREMENT_STAGES.rawOcr}] CER=${rawMetrics.faithful.cer.toFixed(4)} WER=${rawMetrics.faithful.wer.toFixed(4)}, viewer[${SINGLE_PAGE_MEASUREMENT_STAGES.viewerText}] CER=${viewerMetrics.faithful.cer.toFixed(4)} WER=${viewerMetrics.faithful.wer.toFixed(4)}, poppler[${SINGLE_PAGE_MEASUREMENT_STAGES.popplerText}] CER=${popplerMetrics.faithful.cer.toFixed(4)} WER=${popplerMetrics.faithful.wer.toFixed(4)}, words[${SINGLE_PAGE_MEASUREMENT_STAGES.wordCount}]=${result.wordCount}, meanConf[${SINGLE_PAGE_MEASUREMENT_STAGES.meanConfidence}]=${result.meanConfidence === null ? 'n/a' : result.meanConfidence.toFixed(1)}, durationMs=${durationMs.toFixed(1)}\n`,
        );
    }

    const preprocessingMissing = required && hasLegacyCase && !preprocessingCoverage.has('clean-applied');
    const report = {
        schemaVersion: 1,
        mode: 'selected',
        subset: cliOptions.subset,
        selectedCases: selection.cases.map((entry) => entry.id),
        status: preprocessingMissing ? 'incomplete' : allFailures.length === 0 ? 'passed' : 'failed',
        totalDurationMs: Number(process.hrtime.bigint() - runStartedAt) / 1_000_000,
        recognitionPreset,
        preprocessingCoverage: [...preprocessingCoverage],
        measurementStages: SINGLE_PAGE_MEASUREMENT_STAGES,
        provenance,
        cases: caseReports,
        failures: allFailures,
    };
    await writeReportJsonIfRequested(report);
    process.stdout.write(
        `OCR quality subset summary: ${JSON.stringify({
            subset: report.subset,
            status: report.status,
            caseCount: report.cases.length,
            totalDurationMs: Number(report.totalDurationMs.toFixed(1)),
            requiredModels: selection.requiredModels,
            preprocessingCoverage: report.preprocessingCoverage,
            reportJsonPath: cliOptions.reportJsonPath,
        })}\n`,
    );
    if (preprocessingMissing) {
        process.exitCode = 2;
        return;
    }
    if (allFailures.length > 0) {
        throw new Error(`OCR quality subset regression:\n${JSON.stringify(allFailures, null, 2)}`);
    }
}

async function main() {
    // Parse and validate CLI case selection before any model probing or fixture generation.
    cliOptions = parseOcrQualityCorpusArgs(process.argv.slice(2));
    selectedPlan = cliOptions.mode === 'selected' ? resolveOcrQualitySelection(cliOptions.requestedCaseIds, corpusCatalog) : null;
    runStartedAt = process.hrtime.bigint();
    await mkdir(scratchRoot, { recursive: true });
    workDirectory = await mkdtemp(join(scratchRoot, 'evb-ocr-quality-'));

    try {
        const requestedModels = selectedPlan
            ? selectedPlan.requiredModels
            : [
                  ...new Set([
                      ...LANGUAGE_CODES,
                      ...corpus.flatMap((testCase) => testCase.language.split('+')),
                      ...SPECIAL_OCR_QUALITY_CASES.flatMap((special) => special.requiredModels),
                  ]),
              ];
        const needsLegacyFont = !selectedPlan || selectedPlan.cases.some((entry) => entry.kind === 'legacy');
        const needsEarlyPrintFixtures = !selectedPlan || selectedPlan.cases.some((entry) => entry.kind === 'early-print');
        const needsSyriacFixture = !selectedPlan || selectedPlan.cases.some((entry) => entry.kind === 'syriac-fixture');

        recognitionOptions = OCR_QUALITY_RECOGNITION_PRESETS[recognitionPreset];
        if (!recognitionOptions) {
            await reportIncomplete([
                `EVB_OCR_QUALITY_OPTIONS must be one of ${Object.keys(OCR_QUALITY_RECOGNITION_PRESETS).join(', ')}; got ${recognitionPreset}`,
            ]);
        } else {
            const { missing: missingTools, executables } = pdftotextResolutionError
                ? { missing: [pdftotextResolutionError], executables: {} }
                : !pdftotext
                  ? { missing: ['required external PDF oracle is unavailable: pdftotext'], executables: {} }
                  : await probeNativeOcrExecutables();
            if (missingTools.length > 0) {
                await reportIncomplete(missingTools);
            } else {
                const missingModels = probeRequiredModels(requestedModels);
                const missingFixtures = [];
                if (needsEarlyPrintFixtures) {
                    for (const fixturePath of [EARLY_PRINT_FIXTURE_IMAGE, EARLY_PRINT_FIXTURE_GT]) {
                        if (!existsSync(fixturePath)) {
                            missingFixtures.push(`required early-print fixture is missing: ${fixturePath}`);
                        }
                    }
                }
                if (needsSyriacFixture && !existsSync(SYRIAC_EUSEBIUS_DJVU)) {
                    missingFixtures.push(`required Syriac DjVu fixture is missing: ${SYRIAC_EUSEBIUS_DJVU}`);
                }
                if (missingModels.length > 0 || missingFixtures.length > 0) {
                    await reportIncomplete([...missingModels, ...missingFixtures]);
                } else if (needsLegacyFont && !GlobalFonts.registerFromPath(fontPath, 'EvbOcrCorpus')) {
                    await reportIncomplete([`OCR corpus font could not be registered: ${fontPath}`]);
                } else {
                    process.stdout.write(
                        `OCR quality configuration: ${JSON.stringify({
                            mode: cliOptions.mode,
                            subset: cliOptions.subset,
                            recognitionPreset,
                            recognitionOptions,
                            tessdataDirectory,
                            engine: engineProof,
                            cores: engineCores ?? null,
                            memoryMb: engineMemoryMb ?? null,
                        })}\n`,
                    );
                    viewerEngineServer = createEvbEngineServer(engineBinaryPath);
                    if (selectedPlan) {
                        await runSelectedOcrQualityCases({
                            selection: selectedPlan,
                            executables,
                        });
                    } else {
                        // Asserted after the other corpora so every report is printed.
                        const cleanLanguageReport = await runCleanLanguageBenchmark();
                        let degradedReport = null;
                        if (degradedOptIn) {
                            const fixtureDirectory = join(workDirectory, 'ocr-language-quality-degraded-fixture');
                            const fixture = await generateOcrLanguageQualityFixture({
                                repositoryRoot,
                                outputDirectory: fixtureDirectory,
                            });
                            degradedReport = await runDegradedLanguageBenchmark({ fixture });
                            process.stdout.write(`MLOCR-03 degraded raster report: ${JSON.stringify(degradedReport)}\n`);
                        } else {
                            process.stdout.write(
                                'MLOCR-03 degraded raster benchmark skipped; set EVB_OCR_QUALITY_DEGRADED=1 or use the required quality command\n',
                            );
                        }

                        const earlyPrintReport = await runEarlyPrintBreviaryCase(join(workDirectory, 'early-print-breviary-1677'));
                        process.stdout.write(`Early-print breviary report: ${JSON.stringify(earlyPrintReport)}\n`);
                        const syriacReport = await runSyriacEusebiusCase(join(workDirectory, 'syriac-eusebius-p40'));
                        process.stdout.write(`Syriac Eusebius report: ${JSON.stringify(syriacReport)}\n`);

                        const failures = [];
                        const preprocessingCoverage = new Set();
                        for (const [index, testCase] of corpus.entries()) {
                            const caseDirectory = join(workDirectory, testCase.id);
                            await mkdir(caseDirectory, { recursive: true });
                            const pngBytes = await renderCorpusImage(testCase, index);
                            const sourcePdfPath = join(caseDirectory, `${testCase.id}.pdf`);
                            await createLosslessRasterPdf({
                                raster: pngBytes,
                                dpi: 300,
                                outputPath: sourcePdfPath,
                                format: 'png',
                            });
                            // The scan-like legacy diagnostic exists to exercise clean
                            // preprocessing, so it always uses the Poor scan profile.
                            const result = await runEngineSinglePageCase({
                                sourcePdfPath,
                                languages: testCase.language.split('+').filter(Boolean),
                                dpi: 300,
                                options: POOR_SCAN_OCR_RECOGNITION_OPTIONS,
                                scratchDir: join(caseDirectory, 'scratch'),
                                expectNonEmpty: true,
                            });
                            preprocessingCoverage.add(result.preprocessing);
                            const { stdout: searchablePdfText } = await execFileAsync(pdftotext, [result.searchablePdfPath, '-'], {
                                timeout: 30_000,
                            });
                            const viewerText = (await extractViewerPageText(result.searchablePdfPath, [1]))[0] ?? '';
                            const expected = testCase.lines.join('\n');
                            const metrics = measureOcrQuality(expected, result.text);
                            const viewerMetrics = measureOcrQuality(expected, viewerText);
                            const pdfMetrics = measureOcrQuality(expected, searchablePdfText);
                            const faithfulMissingTokens = testCase.criticalTokens.filter(
                                (token) =>
                                    !retainsFaithfulCriticalToken(result.text, token) ||
                                    !retainsFaithfulCriticalToken(viewerText, token) ||
                                    !retainsFaithfulCriticalToken(searchablePdfText, token),
                            );
                            const compatibilityMissingTokens = testCase.criticalTokens.filter(
                                (token) =>
                                    !retainsCriticalToken(result.text, token) ||
                                    !retainsCriticalToken(viewerText, token) ||
                                    !retainsCriticalToken(searchablePdfText, token),
                            );
                            process.stdout.write(
                                `${testCase.id}: faithful CER=${metrics.faithful.cer.toFixed(4)} / ${metrics.faithful.denominator.cer} Unicode scalars, WER=${metrics.faithful.wer.toFixed(4)} / ${metrics.faithful.denominator.wer} tokens (NFC, ${metrics.faithful.tokenizer}); compatibility CER=${metrics.compatibility.cer.toFixed(4)} / ${metrics.compatibility.denominator.cer} Unicode scalars, WER=${metrics.compatibility.wer.toFixed(4)} / ${metrics.compatibility.denominator.wer} tokens (${metrics.compatibility.normalization}, ${metrics.compatibility.tokenizer}); viewer faithful CER=${viewerMetrics.faithful.cer.toFixed(4)}, WER=${viewerMetrics.faithful.wer.toFixed(4)}; searchable PDF faithful CER=${pdfMetrics.faithful.cer.toFixed(4)} / ${pdfMetrics.faithful.denominator.cer} Unicode scalars, WER=${pdfMetrics.faithful.wer.toFixed(4)} / ${pdfMetrics.faithful.denominator.wer} tokens (NFC, ${pdfMetrics.faithful.tokenizer}); searchable PDF compatibility CER=${pdfMetrics.compatibility.cer.toFixed(4)} / ${pdfMetrics.compatibility.denominator.cer} Unicode scalars, WER=${pdfMetrics.compatibility.wer.toFixed(4)} / ${pdfMetrics.compatibility.denominator.wer} tokens (${pdfMetrics.compatibility.normalization}, ${pdfMetrics.compatibility.tokenizer}); words=${result.wordCount}; meanConf=${result.meanConfidence === null ? 'n/a' : result.meanConfidence.toFixed(1)}; empty reference=${metrics.faithful.referenceEmpty}\n`,
                            );
                            if (
                                metrics.faithful.cer > testCase.maxCer ||
                                metrics.faithful.wer > testCase.maxWer ||
                                pdfMetrics.faithful.cer > testCase.maxCer ||
                                pdfMetrics.faithful.wer > testCase.maxWer ||
                                result.wordCount === 0 ||
                                faithfulMissingTokens.length > 0 ||
                                !result.checkpointQuality.passed
                            ) {
                                failures.push({
                                    id: testCase.id,
                                    faithfulActual: metrics.faithful.normalizedActual,
                                    faithfulCer: metrics.faithful.cer,
                                    faithfulWer: metrics.faithful.wer,
                                    faithfulCerDenominator: metrics.faithful.denominator.cer,
                                    faithfulWerDenominator: metrics.faithful.denominator.wer,
                                    compatibilityActual: metrics.compatibility.normalizedActual,
                                    compatibilityCer: metrics.compatibility.cer,
                                    compatibilityWer: metrics.compatibility.wer,
                                    viewerFaithfulCer: viewerMetrics.faithful.cer,
                                    viewerFaithfulWer: viewerMetrics.faithful.wer,
                                    pdfFaithfulActual: pdfMetrics.faithful.normalizedActual,
                                    pdfFaithfulCer: pdfMetrics.faithful.cer,
                                    pdfFaithfulWer: pdfMetrics.faithful.wer,
                                    pdfCompatibilityActual: pdfMetrics.compatibility.normalizedActual,
                                    pdfCompatibilityCer: pdfMetrics.compatibility.cer,
                                    pdfCompatibilityWer: pdfMetrics.compatibility.wer,
                                    maxCer: testCase.maxCer,
                                    maxWer: testCase.maxWer,
                                    faithfulMissingTokens,
                                    compatibilityMissingTokens,
                                    checkpointFailures: result.checkpointQuality.failures,
                                });
                            }
                        }
                        if (!earlyPrintReport.passed) {
                            failures.push({ id: earlyPrintReport.id, failures: earlyPrintReport.failures });
                        }
                        if (!syriacReport.passed) {
                            failures.push({ id: syriacReport.id, failures: syriacReport.failures });
                        }

                        await writeReportJsonIfRequested({
                            schemaVersion: 1,
                            mode: 'full',
                            subset: null,
                            status: failures.length === 0 ? 'passed' : 'failed',
                            totalDurationMs: Number(process.hrtime.bigint() - runStartedAt) / 1_000_000,
                            recognitionPreset,
                            preprocessingCoverage: [...preprocessingCoverage],
                            engine: engineProof,
                            poppler: executables.pdftotext ?? { name: 'pdftotext', binary: pdftotext, version: 'unknown' },
                            cleanLanguageReport,
                            degradedReport,
                            earlyPrintReport,
                            syriacReport,
                            failures,
                        });

                        if (failures.length > 0) {
                            throw new Error(`OCR quality regression:\n${JSON.stringify(failures, null, 2)}`);
                        }
                        assertCleanLanguageReport(cleanLanguageReport);
                        if (required && !preprocessingCoverage.has('clean-applied')) {
                            await reportIncomplete(['required OCR quality coverage did not exercise successful clean preprocessing']);
                        } else {
                            process.stdout.write(
                                `Production coverage: evb-engine native OCR job (real PDF input, per-page checkpoint data, real searchable PDF output); preprocessing=${[...preprocessingCoverage].join(',')}\n`,
                            );
                            process.stdout.write(
                                `Legacy degraded multilingual diagnostic passed (${corpus.length} cases), early-print breviary passed, Syriac Eusebius passed\n`,
                            );
                        }
                    }
                }
            }
        }
    } finally {
        if (viewerEngineServer) {
            await viewerEngineServer.close().catch(() => undefined);
        }
        await rm(workDirectory, {
            recursive: true,
            force: true,
        });
    }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    await main();
}
