import { parseArgs } from 'node:util';
import { resolve } from 'node:path';
import { tsImport } from 'tsx/esm/api';
import { PREBUILT_WASM_FILES } from './wasm-artifacts.mjs';

const { values } = parseArgs({
    options: { probes: { type: 'boolean' }, models: { type: 'string' }, books: { type: 'string' }, 'check-books': { type: 'string' } },
});
const options = { parentURL: import.meta.url, tsconfig: resolve('tsconfig.base.json') };
const modelDir = resolve(values.models ?? 'resources/tesseract/tessdata');
const manifest = values.books ?? values['check-books'];
if (manifest !== undefined) {
    // Do not allow parser errors, paths or subprocess stderr into a report.
    try {
        if (values.books !== undefined && values['check-books'] !== undefined) {
            throw new Error('Choose one mode');
        }
        const { runPrivateBookBenchmark } = await tsImport('./ocrLanguageBookBenchmark.ts', options);
        console.info(
            JSON.stringify(await runPrivateBookBenchmark(manifest, PREBUILT_WASM_FILES, values.books === undefined ? undefined : modelDir)),
        );
    } catch {
        console.error(
            'Private benchmark refused or incomplete. Check the manifest, six-page sample bounds, hashes, Poppler, WASM and model pins locally. No scores were published.',
        );
        process.exitCode = 1;
    }
} else {
    // The default test needs neither a network connection nor installed OCR models.
    const { runLanguageBenchmark } = await tsImport('./ocrLanguageProbeBenchmark.ts', options);
    await runLanguageBenchmark(PREBUILT_WASM_FILES, values.probes ? modelDir : undefined);
}
