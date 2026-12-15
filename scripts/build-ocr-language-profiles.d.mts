import type { TOcrLanguageCode, TOcrLanguageScript } from '@contracts/ocrLanguages';

export function generateOcrLanguageProfiles(options?: { projectRoot?: string }): Promise<boolean>;
export function readOcrLanguageCorpus(
    projectRoot?: string,
): Promise<Array<{ code: TOcrLanguageCode; script: TOcrLanguageScript; train: string; heldOut: string }>>;
