import { rm } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { createCanvas, GlobalFonts } from '@napi-rs/canvas';
import { AVAILABLE_OCR_LANGUAGES, type TOcrLanguageCode, type TOcrLanguageScript } from '@contracts/ocrLanguages';
import { readOcrLanguageCorpus } from '@scripts/build-ocr-language-profiles.mjs';
import { identifyTextLanguage } from '@scripts/lib/identifyTextLanguage';
import {
    createPrivateBenchmarkTempDir,
    recognizePdfPagesWithEvbEngine,
    writeLosslessPngPdf,
    type IOcrRecognizedWord,
} from '@scripts/lib/ocrLanguageBenchmarkEngine';
import { foldOcrLanguageText, ocrLanguageWords } from '@scripts/lib/ocrLanguageFeatures';
import { editDistance, tokenizeFaithfulOcrWords } from '@scripts/ocrQualityMetrics.mjs';

export interface IProbeBenchmarkOptions {
    readonly binaryPath?: string;
}

export function renderProbeParagraph(words: readonly string[], dpi: number, face: 'Sans' | 'Serif') {
    const family = 'EvbProbe' + face;
    if (
        !GlobalFonts.has(family) &&
        !GlobalFonts.registerFromPath(resolve('scripts/fixtures/ocr-language-fonts/Noto' + face + '-Regular.ttf'), family)
    ) {
        throw new Error('Missing benchmark font: ' + family);
    }
    const width = Math.round(6.8 * dpi);
    const left = Math.round(0.18 * dpi);
    const px = (11 * dpi) / 72;
    const lineHeight = Math.round(px * 1.52);
    const font = px + 'px ' + family;
    const measure = createCanvas(1, 1).getContext('2d');
    measure.font = font;
    const lines: string[] = [];
    let line = '';
    for (const word of words) {
        const next = line ? line + ' ' + word : word;
        if (line && measure.measureText(next).width > width - 2 * left) {
            lines.push(line);
            line = word;
        } else {
            line = next;
        }
    }
    if (line) {
        lines.push(line);
    }
    const height = lines.length * lineHeight + left * 2;
    const canvas = createCanvas(width, height);
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#fff';
    ctx.fillRect(0, 0, width, height);
    ctx.fillStyle = '#121212';
    ctx.font = font;
    lines.forEach((text, index) => ctx.fillText(text, left, left + index * lineHeight + px));
    return new Uint8Array(canvas.toBuffer('image/png'));
}

export async function* readLatinProbePages(
    model: 'fra' | 'eng',
    dpi: 200 | 300,
    modelDir: string,
    options: IProbeBenchmarkOptions = {},
): AsyncGenerator<{
    readonly code: TOcrLanguageCode;
    readonly index: number;
    readonly dpi: 200 | 300;
    readonly model: 'fra' | 'eng';
    readonly words: readonly IOcrRecognizedWord[];
    readonly expectedText: string;
}> {
    const samples: Array<{
        readonly code: TOcrLanguageCode;
        readonly index: number;
        readonly png: Uint8Array;
        readonly expectedText: string;
        readonly dpi: number;
    }> = [];
    for (const { code, script, heldOut } of await readOcrLanguageCorpus()) {
        if (script !== 'latin') {
            continue;
        }
        const words = heldOut.split(' ');
        for (let index = 0; index < 3; index++) {
            const input = words.slice(index * 150, (index + 1) * 150);
            samples.push({
                code,
                index,
                expectedText: input.join(' '),
                png: renderProbeParagraph(input, dpi, index === 1 ? 'Sans' : 'Serif'),
                dpi,
            });
        }
    }

    const workDir = await createPrivateBenchmarkTempDir('evb-ocr-probe-');
    try {
        const pdfPath = join(workDir, `latin-probe-${model}-${dpi}.pdf`);
        await writeLosslessPngPdf(samples, pdfPath);
        const recognized = await recognizePdfPagesWithEvbEngine({
            pdfPath,
            model,
            modelDir,
            dpi,
            ...(options.binaryPath !== undefined ? { binaryPath: options.binaryPath } : {}),
        });
        for (let pageIndex = 0; pageIndex < samples.length; pageIndex++) {
            const sample = samples[pageIndex]!;
            const page = recognized.get(pageIndex + 1);
            yield {
                code: sample.code,
                index: sample.index,
                dpi,
                model,
                words: page?.words ?? [],
                expectedText: sample.expectedText,
            };
        }
    } finally {
        await rm(workDir, { recursive: true, force: true });
    }
}

interface ITrial {
    code: TOcrLanguageCode;
    predicted: TOcrLanguageCode;
    margin: number;
    confident: boolean;
}

function summarize(rows: ITrial[], title: string) {
    const correct = rows.filter(({ code, predicted, confident }) => confident && code === predicted).length;
    const accuracy = correct / rows.length;
    const abstain = rows.filter((item) => !item.confident).length;
    console.info(
        title +
            ': ' +
            correct +
            '/' +
            rows.length +
            ' correct; ' +
            abstain +
            ' below proposal threshold; min margin ' +
            Math.min(...rows.map((item) => item.margin)).toFixed(3),
    );
    return accuracy;
}

function trial(code: TOcrLanguageCode, script: TOcrLanguageScript, text: string, exact: boolean): ITrial {
    const result = identifyTextLanguage(text, script, exact);
    return { code, predicted: result.code, margin: result.margin, confident: result.plausible && result.confidence >= 0.9 };
}

const PAIRS = [
    ['ces', 'slk'],
    ['rus', 'ukr', 'bul', 'srp'],
    ['spa', 'por'],
    ['hrv', 'slk'],
] as const satisfies readonly (readonly TOcrLanguageCode[])[];

const LATIN_CODES = AVAILABLE_OCR_LANGUAGES.filter((language) => language.script === 'latin').map((language) => language.code);

type TProbeTrial = ITrial & { readonly expectedText: string; readonly recognizedText: string };

export function scoreLatinProbes(rows: readonly TProbeTrial[]) {
    const scores = new Map<TOcrLanguageCode, number>();
    const failures: string[] = [];
    for (const code of LATIN_CODES) {
        const samples = rows.filter((row) => row.code === code);
        if (samples.length !== 3 || samples.some((row) => !row.confident || ocrLanguageWords(row.recognizedText).length < 50)) {
            failures.push('Missing or unreadable synthetic OCR control for ' + code);
        }
        for (const [index, sample] of samples.entries()) {
            const reference = tokenizeFaithfulOcrWords(foldOcrLanguageText(sample.expectedText));
            const reading = tokenizeFaithfulOcrWords(foldOcrLanguageText(sample.recognizedText));
            const errors = editDistance(reference, reading);
            if (errors > 0.1 * reference.length) {
                failures.push(
                    `Incomplete or unexpected synthetic OCR text for ${code}, sample ${index + 1}: ${errors} word edits for ${reference.length} words`,
                );
            }
        }
        scores.set(code, samples.filter((row) => row.predicted === code).length / 3);
    }
    if (rows.length !== LATIN_CODES.length * 3 || rows.filter((row) => row.code === row.predicted).length / rows.length < 0.98) {
        failures.push('Insufficient clean Latin OCR accuracy');
    }
    if (failures.length) {
        throw new Error(failures.join('\n'));
    }
    return scores;
}

export async function runLanguageBenchmark(modelDir?: string, options: IProbeBenchmarkOptions = {}) {
    const corpus = await readOcrLanguageCorpus();
    for (const n of [50, 150]) {
        for (const folded of [false, true]) {
            const rows: ITrial[] = [];
            for (const { code, script, heldOut } of corpus) {
                const words = ocrLanguageWords(heldOut);
                for (let offset = 0; offset + n <= words.length; offset += n) {
                    const text = words.slice(offset, offset + n).join(' ');
                    rows.push(trial(code, script, folded ? foldOcrLanguageText(text) : text, !folded));
                }
            }
            const title = (folded ? 'folded' : 'clean') + ' ' + n;
            if (new Set(rows.map((row) => row.code)).size !== corpus.length || summarize(rows, title) < 0.99) {
                throw new Error('Failed ' + title);
            }
            for (const pair of PAIRS) {
                const subset = rows.filter((row) => pair.some((code) => row.code === code));
                if (summarize(subset, pair.join('/')) < (n === 50 ? 0.95 : 0.98)) {
                    throw new Error('Confusable language gate failed: ' + pair.join('/'));
                }
            }
            summarize(
                rows.filter((row) => row.code === 'dan' || row.code === 'nor'),
                'dan/nor',
            );
        }
    }
    if (!modelDir) {
        return;
    }
    const probeFailures: string[] = [];
    const results = new Map<string, ReturnType<typeof scoreLatinProbes>>();
    for (const model of ['fra', 'eng'] as const) {
        for (const dpi of [200, 300] as const) {
            const trials: TProbeTrial[] = [];
            for await (const { code, words, expectedText } of readLatinProbePages(model, dpi, modelDir, options)) {
                const text = words
                    .filter((word) => word.confidence >= 30)
                    .map((word) => word.text)
                    .join(' ');
                trials.push({ ...trial(code, 'latin', text, model === 'fra'), expectedText, recognizedText: text });
            }
            const name = model + dpi;
            summarize(trials, name);
            let scores;
            try {
                scores = scoreLatinProbes(trials);
            } catch (error) {
                probeFailures.push(name + ': ' + (error instanceof Error ? error.message : String(error)));
                continue;
            }
            console.info(
                name + ' per language: ' + [...scores].map(([code, accuracy]) => code + ':' + Math.round(accuracy * 3) + '/3').join(' '),
            );
            results.set(name, scores);
        }
    }
    if (probeFailures.length) {
        throw new Error(probeFailures.join('\n'));
    }
    let tie = true;
    for (const code of LATIN_CODES) {
        const french = results.get('fra200')!.get(code)!;
        const english = results.get('eng200')!.get(code)!;
        if (french < english || french + 0.01 < results.get('fra300')!.get(code)!) {
            throw new Error('Revisit the Latin probe recipe and DPI for ' + code + ' before shipping.');
        }
        tie &&= Math.abs(french - english) <= 0.005;
    }
    console.info(tie ? 'All languages tied at 200 DPI: prefer a cached model.' : 'Review bundling the French probe.');
}
