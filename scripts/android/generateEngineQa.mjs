import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { GlobalFonts } from '@napi-rs/canvas';
import { decodePng as decode } from '../lib/raster-io-codec.mjs';
import { tsImport } from 'tsx/esm/api';
import { renderCorpusImage } from '../ocrLanguageQualityFixtures.mjs';

const root = process.argv[2];
if (!root || !GlobalFonts.registerFromPath('tests/fixtures/fonts/liberation-sans/LiberationSans-Regular.ttf', 'EvbOcrCorpus')) {
    throw new Error('Missing engine qualification directory or corpus font');
}
const { createTesseractPassPlan } = await tsImport('../../packages/ocr-core/tesseractRecipe.ts', import.meta.url);
const { createPpmRaster, packRgbaRowToPnm } = await tsImport('../../packages/ocr-core/ppmRaster.ts', import.meta.url);
const { getOcrModelDownloadUrl } = await tsImport('../../packages/contracts/ocrLanguages.ts', import.meta.url);
const corpus = JSON.parse(await readFile('scripts/fixtures/ocr-quality-corpus.json', 'utf8'));
await mkdir(join(root, 'debug'), { recursive: true });
await mkdir(join(root, 'androidTest'), { recursive: true });
const recipes = [];
for (const [index, entry] of corpus.entries()) {
    const { width, height, channels, data } = decode(renderCorpusImage(entry, index));
    const raster = createPpmRaster(width, height);
    if (channels === 4) {
        packRgbaRowToPnm(data, 0, width * height, 3, raster.image, raster.offset);
    } else if (channels === 3) {
        raster.image.set(data, raster.offset);
    } else {
        throw new Error('Unexpected corpus image encoding');
    }
    await writeFile(join(root, 'androidTest', `page-${index}.ppm`), raster.image);
    const pass = createTesseractPassPlan({ languages: entry.language.split('+'), dpi: 300, outputBase: '/work/recognition' });
    const models = pass.models.map((/** @type {string} */ code) => ({ code, url: getOcrModelDownloadUrl(code) }));
    recipes.push({ id: entry.id, pass, models, pageBytes: raster.image.byteLength });
}
await writeFile(join(root, 'debug', 'engine-recipes.json'), JSON.stringify(recipes));
