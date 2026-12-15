import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstat, readFile, realpath } from 'node:fs/promises';
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { promisify } from 'node:util';
import { finished } from 'node:stream/promises';
import * as v from 'valibot';
import { BROWSER_OCR_ENGINE_OUTPUT_BASE } from '@contracts/browserOcrEngine';
import { AVAILABLE_OCR_LANGUAGES, type TOcrLanguageCode } from '@contracts/ocrLanguages';
import { cropPnmBytes, parsePnmHeader } from '@ocr-core/ppmRaster';
import { readHocrPages } from '@ocr-core/hocrReading';
import { identifyTextLanguage } from '@ocr-core/identifyTextLanguage';
import { createTesseractPassPlan } from '@ocr-core/tesseractRecipe';
import { resolveExternalPdfOracle } from '@scripts/externalPdfOracle.mjs';
import { createProbeBenchmarkEngine } from '@scripts/ocrLanguageProbeBenchmark';

const run = promisify(execFile);
const language = v.picklist(AVAILABLE_OCR_LANGUAGES.map(({ code }) => code));
const book = v.pipe(
    v.strictObject({
        id: v.pipe(v.string(), v.regex(/^B(?:0[1-9]|1[0-9]|2[0-4])$/u)),
        sha256: v.pipe(v.string(), v.regex(/^[0-9a-f]{64}$/u)),
        primary: language,
        secondary: v.optional(language),
    }),
    v.check((row) => row.primary !== row.secondary),
);

export const PRIVATE_OCR_BOOKS_SCHEMA = v.strictObject({
    version: v.literal(1),
    manualLabels: v.literal(true),
    heldOut: v.literal(true),
    books: v.pipe(
        v.array(book),
        v.length(24),
        v.check((rows) => new Set(rows.map((row) => row.id)).size === 24 && new Set(rows.map((row) => row.sha256)).size === 24),
    ),
});

async function ordinaryFile(path: string, maximum: number) {
    const entry = await lstat(path);
    if (!entry.isFile() || entry.size > maximum || entry.size === 0) {
        throw new Error('Expected a bounded regular file');
    }
    return readFile(path);
}

export function validateSamplePages(info: string) {
    const sizes = [...info.matchAll(/^Page\s+(\d+) size:\s+([\d.]+) x ([\d.]+) pts/gmu)];
    if (
        !/^Pages:\s+6\s*$/mu.test(info) ||
        sizes.length !== 6 ||
        sizes.some((match, index) => {
            const width = Math.ceil((Number(match[2]) * 200) / 72);
            const height = Math.ceil((Number(match[3]) * 200) / 72);
            return (
                Number(match[1]) !== index + 1 ||
                !(width > 0 && height > 0 && width <= 12000 && height <= 12000 && width * height <= 6_000_000)
            );
        })
    ) {
        throw new Error('Expected six pages bounded at 200 DPI');
    }
}

async function readVerifiedSample(directory: string, row: v.InferOutput<typeof book>) {
    const bytes = await ordinaryFile(join(directory, row.id + '.pdf'), 64 * 1024 * 1024);
    if (createHash('sha256').update(bytes).digest('hex') !== row.sha256) {
        throw new Error('Sample digest mismatch');
    }
    return bytes;
}

// Do not reopen a path after verifying its contents. Poppler reads exactly
// the hashed bytes from stdin, even if a file changes during a long run.
async function runOnSample(tool: string, args: string[], bytes: Buffer) {
    const task = run(tool, [...args, '-'], {
        env: { ...process.env, LC_ALL: 'C' },
        encoding: 'buffer',
        maxBuffer: 8 * 1024 * 1024,
        timeout: 60_000,
    });
    const input = task.child.stdin!;
    const drain = finished(input);
    input.end(bytes);
    const [{ stdout }] = await Promise.all([task, drain]);
    return stdout;
}

export async function verifyBookSamples(manifestPath: string) {
    if (process.env.CI || process.env.GITHUB_ACTIONS) {
        throw new Error('Private benchmark refused in CI');
    }
    const directory = await realpath(dirname(resolve(manifestPath)));
    const outside = relative(await realpath(resolve(import.meta.dirname, '..')), directory);
    if (!isAbsolute(outside) && outside !== '..' && !outside.startsWith('..' + sep)) {
        throw new Error('Keep private samples outside the checkout');
    }
    const manifest = v.parse(PRIVATE_OCR_BOOKS_SCHEMA, JSON.parse((await ordinaryFile(manifestPath, 64 * 1024)).toString('utf8')));
    const pdfinfo = resolveExternalPdfOracle('pdfinfo');
    for (const row of manifest.books) {
        const bytes = await readVerifiedSample(directory, row);
        const stdout = await runOnSample(pdfinfo, ['-f', '1', '-l', '6', '-box'], bytes);
        validateSamplePages(stdout.toString('utf8'));
    }
    return { directory, books: manifest.books };
}

/**
 * Held-out probe baseline, not a product result. Read every six-page sample
 * with the same models, independent of its labels. Only aggregate counts
 * escape this function. Poppler is a local test oracle, never a runtime port.
 */
export async function runPrivateBookBenchmark(
    manifestPath: string,
    files: Parameters<typeof createProbeBenchmarkEngine>[1],
    modelDir?: string,
) {
    const { books, directory } = await verifyBookSamples(manifestPath);
    if (!modelDir) {
        return { verifiedSamples: books.length };
    }
    const rasterize = resolveExternalPdfOracle('pdftoppm');
    const engine = createProbeBenchmarkEngine(modelDir, files);
    const results = [];
    try {
        for (const model of ['fra', 'eng', 'rus'] as const) {
            const script = model === 'rus' ? 'cyrillic' : 'latin';
            const pass = createTesseractPassPlan({
                outputBase: BROWSER_OCR_ENGINE_OUTPUT_BASE,
                languages: [model],
                dpi: 200,
                options: { qualityProfile: 'balanced' },
            });
            let primaryBooks = 0;
            let primaryMatches = 0;
            let secondaryBooks = 0;
            let secondaryObserved = 0;
            let abstentions = 0;
            for (const row of books) {
                const bytes = await readVerifiedSample(directory, row);
                const votes = new Map<TOcrLanguageCode, number>();
                for (let page = 1; page <= 6; page++) {
                    const stdout = await runOnSample(
                        rasterize,
                        ['-gray', '-cropbox', '-singlefile', '-f', String(page), '-l', String(page), '-r', '200'],
                        bytes,
                    );
                    const header = parsePnmHeader(stdout);
                    if (!header || header.width * header.height > 6_000_000) {
                        throw new Error('Expected a bounded PGM page');
                    }
                    const band = cropPnmBytes(stdout, [0, header.height * 0.12, header.width, header.height * 0.88]);
                    if (!band) {
                        throw new Error('Empty body band');
                    }
                    const result = await engine({ image: band.bytes, passes: [pass] });
                    const pages = readHocrPages(new TextDecoder().decode(result.passes[0]!.outputs[0]!));
                    for (const paragraph of pages.flatMap((item) => item.blocks.flatMap((block) => block.paragraphs))) {
                        const text = paragraph.lines
                            .flatMap((line) => line.words.filter((word) => word.confidence >= 30).map((word) => word.text))
                            .join(' ');
                        const letters = text.match(/\p{L}/gu)?.length ?? 0;
                        if (letters < 25) {
                            continue;
                        }
                        const match = identifyTextLanguage(text, script, model === 'fra');
                        if (match.plausible && match.confidence >= 0.9) {
                            votes.set(match.code, (votes.get(match.code) ?? 0) + letters);
                        }
                    }
                }
                const first = [...votes].sort((a, b) => b[1] - a[1])[0]?.[0];
                if (AVAILABLE_OCR_LANGUAGES.some((item) => item.code === row.primary && item.script === script)) {
                    primaryBooks++;
                    if (!first) {
                        abstentions++;
                    }
                    if (first === row.primary) {
                        primaryMatches++;
                    }
                }
                if (row.secondary && AVAILABLE_OCR_LANGUAGES.some((item) => item.code === row.secondary && item.script === script)) {
                    secondaryBooks++;
                    if (votes.has(row.secondary)) {
                        secondaryObserved++;
                    }
                }
            }
            results.push({ model, primaryBooks, primaryMatches, abstentions, secondaryBooks, secondaryObserved });
        }
        return { verifiedSamples: books.length, probeBaselines: results };
    } finally {
        engine.dispose();
    }
}
