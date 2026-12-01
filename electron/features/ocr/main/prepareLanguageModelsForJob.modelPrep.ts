import {existsSync} from 'fs';
import {join} from 'path';
import {ensureRuntimeTessdataSeeded, ensureTessdataLanguages, getRuntimeTessdataDir} from '@electron/features/ocr/languageModels';
import {createLogger} from '@electron/utils/createLogger';
import type {IOcrModelDownloadProgress} from '@contracts/electronApiOcr';

const log = createLogger('ocr-ipc');

function logMissingLanguageModels(languages: readonly string[]) {
    const tessdataDir = getRuntimeTessdataDir();
    const missingLanguages = languages.filter((languageCode) => !existsSync(join(tessdataDir, `${languageCode}.traineddata`)));
    if (missingLanguages.length > 0) {
        log.warn(`Missing OCR language models in ${tessdataDir}; downloading: ${missingLanguages.join(', ')}`);
    }
}

/** Installs the models of the languages an OCR job's selected pages are read in. */
export async function prepareLanguageModelsForJob(
    languages: readonly string[],
    signal: AbortSignal,
    onProgress: (progress: IOcrModelDownloadProgress) => void,
) {
    await ensureRuntimeTessdataSeeded({signal});
    logMissingLanguageModels(languages);
    await ensureTessdataLanguages([...languages], {
        signal,
        onProgress,
    });
}
