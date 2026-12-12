import { readFile, writeFile } from 'node:fs/promises';
import { basename, join, resolve } from 'node:path';
import { runScanCleanupEngineManifest } from '@scripts/scanCleanupCliAdapters';
import type { INativeScanCleanupManifestV3 } from '@contracts/scan-cleanup/nativeProtocolV3';

const directory = process.argv[2];
if (directory === undefined) {
    throw new Error('Usage: run-scan-cleanup-stroke-calibration.ts <output-directory>');
}

const manifest = JSON.parse(
    await readFile(new URL('./stroke-weight-oracle/calibration/render-manifest.json', import.meta.url), 'utf8'),
) as INativeScanCleanupManifestV3;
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
