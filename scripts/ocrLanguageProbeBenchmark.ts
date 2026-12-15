import { loadVerifiedWasmModule } from '@node-runtime/verifiedWasmLoader';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createCanvas, GlobalFonts } from '@napi-rs/canvas';
import { BROWSER_OCR_ENGINE_OUTPUT_BASE } from '@contracts/browserOcrEngine';
import { AVAILABLE_OCR_LANGUAGES, OCR_LANGUAGE_MODEL_SHA256, type TOcrModelCode } from '@contracts/ocrLanguages';
import { createPpmRaster, writePpmTile } from '@ocr-core/ppmRaster';
import { createTesseractEngine } from '@ocr-core/tesseractEngine';
import { createTesseractPassPlan } from '@ocr-core/tesseractRecipe';
import { readOcrLanguageCorpus } from '@scripts/build-ocr-language-profiles.mjs';
import { identifyTextLanguage } from '@ocr-core/identifyTextLanguage';
import { readHocrPages } from '@ocr-core/hocrReading';
import { foldOcrLanguageText, ocrLanguageWords } from '@ocr-core/ocrLanguageFeatures';
import type { TOcrLanguageCode, TOcrLanguageScript } from '@contracts/ocrLanguages';

interface IEngineFile {
    readonly publicRelativePath: string;
    readonly sha256: string;
}

async function readPinned(path: string, sha256: string) {
    const bytes = await readFile(path);
    if (createHash('sha256').update(bytes).digest('hex') !== sha256) {
        throw new Error('Unverified OCR benchmark input: ' + path);
    }
    return new Uint8Array(bytes);
}

export function createProbeBenchmarkEngine(modelDir: string, files: readonly IEngineFile[]) {
    return createTesseractEngine({
        loadEngine: async () => {
            const script = files.find((file) => file.publicRelativePath === 'public/wasm/evb-tesseract.mjs')!;
            const wasm = files.find((file) => file.publicRelativePath === 'public/wasm/evb-tesseract.wasm')!;
            await readPinned(script.publicRelativePath, script.sha256);
            const { module } = await loadVerifiedWasmModule({
                role: 'ocr',
                filePath: resolve(wasm.publicRelativePath),
                expectedSha256: wasm.sha256,
            });
            const { default: factory } = await import(pathToFileURL(resolve(script.publicRelativePath)).href);
            return { factory, module };
        },
        loadModel: (code: TOcrModelCode) => readPinned(resolve(modelDir, code + '.traineddata'), OCR_LANGUAGE_MODEL_SHA256[code]),
    });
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
    const raster = createPpmRaster(width, height, 1);
    writePpmTile(raster, width, ctx.getImageData(0, 0, width, height).data, 0, 0, width, height);
    return raster.image;
}

export async function* readLatinProbePages(model: 'fra' | 'eng', dpi: 200 | 300, modelDir: string, files: readonly IEngineFile[]) {
    const engine = createProbeBenchmarkEngine(modelDir, files);
    try {
        const pass = createTesseractPassPlan({
            outputBase: BROWSER_OCR_ENGINE_OUTPUT_BASE,
            languages: [model],
            dpi,
            options: { qualityProfile: 'balanced' },
        });
        for (const { code, script, heldOut } of await readOcrLanguageCorpus()) {
            if (script !== 'latin') {
                continue;
            }
            const words = heldOut.split(' ');
            for (let index = 0; index < 3; index++) {
                const input = words.slice(index * 150, (index + 1) * 150);
                const image = renderProbeParagraph(input, dpi, index === 1 ? 'Sans' : 'Serif');
                const result = await engine({ image, passes: [pass] });
                yield { code, index, dpi, model, hocr: new TextDecoder().decode(result.passes[0]!.outputs[0]!) };
            }
        }
    } finally {
        engine.dispose();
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

export function scoreLatinProbes(rows: readonly ITrial[]) {
    const scores = new Map<TOcrLanguageCode, number>();
    for (const code of LATIN_CODES) {
        const samples = rows.filter((row) => row.code === code);
        if (samples.length !== 3 || samples.some((row) => !row.confident)) {
            throw new Error('Missing or unreadable synthetic OCR control for ' + code);
        }
        scores.set(code, samples.filter((row) => row.predicted === code).length / 3);
    }
    if (rows.length !== LATIN_CODES.length * 3 || rows.filter((row) => row.code === row.predicted).length / rows.length < 0.98) {
        throw new Error('Insufficient clean Latin OCR accuracy');
    }
    return scores;
}

export async function runLanguageBenchmark(files: readonly IEngineFile[], modelDir?: string) {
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
    const results = new Map<string, ReturnType<typeof scoreLatinProbes>>();
    for (const model of ['fra', 'eng'] as const) {
        for (const dpi of [200, 300] as const) {
            const trials: ITrial[] = [];
            for await (const { code, hocr } of readLatinProbePages(model, dpi, modelDir, files)) {
                const words = readHocrPages(hocr).flatMap((page) =>
                    page.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines.flatMap((line) => line.words))),
                );
                const text = words
                    .filter((word) => word.confidence >= 30)
                    .map((word) => word.text)
                    .join(' ');
                if (ocrLanguageWords(text).length < 50) {
                    throw new Error('Unreadable probe page: ' + code + ' ' + model + ' ' + dpi);
                }
                trials.push(trial(code, 'latin', text, model === 'fra'));
            }
            const name = model + dpi;
            summarize(trials, name);
            const scores = scoreLatinProbes(trials);
            console.info(
                name + ' per language: ' + [...scores].map(([code, accuracy]) => code + ':' + Math.round(accuracy * 3) + '/3').join(' '),
            );
            results.set(name, scores);
        }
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
