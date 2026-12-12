import { readFile, writeFile } from 'node:fs/promises';
import { basename, join, resolve } from 'node:path';
import * as v from 'valibot';
import { runScanCleanupEngineManifest } from '@scripts/scanCleanupCliAdapters';

const calibrationManifestSchema = v.looseObject({
    pages: v.array(
        v.looseObject({
            inputPath: v.string(),
            pageMetadataPath: v.string(),
            outputs: v.array(
                v.looseObject({
                    outputPath: v.string(),
                    metadataPath: v.string(),
                }),
            ),
        }),
    ),
});

const directory = process.argv[2];
if (directory === undefined) {
    throw new Error('Usage: run-scan-cleanup-stroke-calibration.ts <output-directory>');
}

const rawManifest: unknown = JSON.parse(
    await readFile(new URL('./stroke-weight-oracle/calibration/render-manifest.json', import.meta.url), 'utf8'),
);
const manifest = v.parse(calibrationManifestSchema, rawManifest);
const outputRoot = resolve(directory);
const outputPath = (value: string) => join(outputRoot, basename(value));
for (const page of manifest.pages) {
    page.inputPath = resolve(page.inputPath);
    page.pageMetadataPath = outputPath(page.pageMetadataPath);
    for (const output of page.outputs) {
        output.outputPath = outputPath(output.outputPath);
        output.metadataPath = outputPath(output.metadataPath);
    }
}
const manifestPath = join(outputRoot, 'render-manifest.json');
await writeFile(manifestPath, JSON.stringify(manifest));
await runScanCleanupEngineManifest(
    resolve('public/wasm/evb-scan-cleanup.wasm'),
    manifestPath,
    new AbortController().signal,
    (level, message) => {
        if (level !== 'debug') {
            console.error(message);
        }
    },
    () => {},
);
