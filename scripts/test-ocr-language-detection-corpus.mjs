import { readdir, readFile } from 'node:fs/promises';
import { parseArgs } from 'node:util';
import { resolve } from 'node:path';
import { tsImport } from 'tsx/esm/api';

const { values } = parseArgs({
    options: {
        parity: { type: 'boolean' },
        pages: { type: 'string' },
        probes: { type: 'boolean' },
        models: { type: 'string' },
        books: { type: 'string' },
        'check-books': { type: 'string' },
    },
});
const options = { parentURL: import.meta.url, tsconfig: resolve('tsconfig.base.json') };
const modelDir = resolve(values.models ?? 'resources/tesseract/tessdata');
const manifest = values.books ?? values['check-books'];
if (values.parity) {
    const { readOcrLanguageCorpus } = await tsImport('./build-ocr-language-profiles.mjs', options);
    const { identifyTextLanguage } = await tsImport('./lib/identifyTextLanguage.ts', options);
    const { foldOcrLanguageText, ocrLanguageWords } = await tsImport('./lib/ocrLanguageFeatures.ts', options);
    for (const { script, heldOut } of await readOcrLanguageCorpus()) {
        const words = ocrLanguageWords(heldOut);
        for (const size of [50, 150]) {
            for (let i = 0; i + size <= words.length; i += size) {
                const raw = words.slice(i, i + size).join(' ');
                for (const exact of [true, false]) {
                    const text = exact ? raw : foldOcrLanguageText(raw);
                    console.info(JSON.stringify({ text, script, exact, ...identifyTextLanguage(text, script, exact) }));
                }
            }
        }
    }
} else if (values.pages !== undefined) {
    const { identifyTextLanguage } = await tsImport('./lib/identifyTextLanguage.ts', options);
    const counts = new Map();
    for (const file of await readdir(values.pages, { withFileTypes: true })) {
        if (file.isFile() && file.name.endsWith('.txt')) {
            const text = await readFile(resolve(values.pages, file.name), 'utf8');
            const result = identifyTextLanguage(text, 'latin', false);
            const key = result.plausible ? result.code : 'implausible';
            counts.set(key, (counts.get(key) ?? 0) + 1);
        }
    }
    console.info(JSON.stringify(Object.fromEntries(counts)));
} else if (manifest !== undefined) {
    // Do not allow parser errors, paths or subprocess stderr into a report.
    try {
        if (values.books !== undefined && values['check-books'] !== undefined) {
            throw new Error('Choose one mode');
        }
        const { runPrivateBookBenchmark } = await tsImport('./ocrLanguageBookBenchmark.ts', options);
        console.info(JSON.stringify(await runPrivateBookBenchmark(manifest, values.books === undefined ? undefined : modelDir)));
    } catch {
        console.error(
            'Private benchmark refused or incomplete. Check the manifest, six-page sample bounds, hashes, Poppler, evb-engine and model pins locally. No scores were published.',
        );
        process.exitCode = 1;
    }
} else {
    // The default test needs neither a network connection nor installed OCR models.
    const { runLanguageBenchmark } = await tsImport('./ocrLanguageProbeBenchmark.ts', options);
    await runLanguageBenchmark(values.probes ? modelDir : undefined);
}
