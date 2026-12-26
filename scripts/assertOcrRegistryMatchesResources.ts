import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import { OCR_MODEL_CODES, OCR_MODEL_SUBLANGUAGES, type TOcrModelCode } from '@contracts/ocrLanguages';
import { readTraineddataComponent, TRAINEDDATA_CONFIG } from '@ocr-core/readTraineddataWordList';

const tessdataRelativePath = 'resources/tesseract/tessdata';

/** Reads the full staged tessdata_best set that development and CI OCR lanes use. */
export async function assertOcrRegistryMatchesResources(root: string) {
    const registryCodes: TOcrModelCode[] = [...OCR_MODEL_CODES].sort();
    const tessdataDirectory = path.join(root, tessdataRelativePath);
    const tessdataCodes = (await readdir(tessdataDirectory, { withFileTypes: true }))
        .filter((entry) => entry.isFile() && entry.name.endsWith('.traineddata'))
        .map((entry) => entry.name.slice(0, -'.traineddata'.length))
        .sort();
    const missingModels = registryCodes.filter((code) => !tessdataCodes.includes(code));
    const unregisteredModels = tessdataCodes.filter((code) => !OCR_MODEL_CODES.some((registered) => registered === code));

    if (missingModels.length > 0 || unregisteredModels.length > 0) {
        throw new Error(
            [
                'OCR registry and tessdata_best resources are out of sync.',
                `Missing traineddata: ${missingModels.join(', ') || '(none)'}`,
                `Unregistered traineddata: ${unregisteredModels.join(', ') || '(none)'}`,
            ].join('\n'),
        );
    }

    // Tesseract silently reads without a sub-language its model's config names but cannot find.
    const unlisted: string[] = [];
    for (const code of registryCodes) {
        const config = readTraineddataComponent(await readFile(path.join(tessdataDirectory, `${code}.traineddata`)), TRAINEDDATA_CONFIG);
        const named = new TextDecoder().decode(config ?? new Uint8Array()).match(/^tessedit_load_sublangs\s+(\S+)/mu)?.[1] ?? '';
        if (named !== (OCR_MODEL_SUBLANGUAGES[code] ?? []).map((entry) => entry.replace(/^~/u, '')).join('+')) {
            unlisted.push(`${code} loads ${named || 'none'}`);
        }
    }
    if (unlisted.length > 0) {
        throw new Error(`OCR registry sub-languages differ from the models' tessedit_load_sublangs: ${unlisted.join(', ')}`);
    }
}
